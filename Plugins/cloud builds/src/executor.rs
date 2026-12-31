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
    pub remote_cache: Option<crate::cache::RemoteCacheConfig>,
}

impl LocalExecutor {
    pub fn new(cache_dir: impl Into<PathBuf>, artifact_dir: impl Into<PathBuf>) -> Self {
        Self { cache_dir: cache_dir.into(), artifact_dir: artifact_dir.into(), default_timeout_seconds: 900, remote_cache: None }
    }

    pub fn with_remote_cache(mut self, base_url: impl Into<String>, token: impl Into<String>) -> Self {
        self.remote_cache = Some(crate::cache::RemoteCacheConfig { base_url: base_url.into().trim_end_matches('/').to_string(), token: token.into() });
        self
    }

    async fn restore_remote_cache(&self, build_key: &str, entry: &Path) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let Some(remote) = &self.remote_cache else { return Ok(false); };
        let client = cache::remote_cache_client(&remote.base_url)?;
        let response = client.get(format!("{}/v1/cache/index/{build_key}", remote.base_url)).bearer_auth(&remote.token).send().await?;
        if response.status() == reqwest::StatusCode::NOT_FOUND { return Ok(false); }
        let index: crate::cache::RemoteCacheIndex = response.error_for_status()?.json().await?;
        if index.schema_version != 1 || index.build_key != build_key || index.manifest.build_key != build_key
            || index.manifest.schema_version != 3 || index.manifest.artifacts.is_empty()
            || index.manifest.artifacts.first().map(|a| a.sha256.as_str()) != Some(index.manifest.artifact_sha256.as_str()) { return Ok(false); }
        let mut seen_names = std::collections::BTreeSet::new();
        let artifacts_dir = entry.join("artifacts");
        tokio::fs::create_dir_all(&artifacts_dir).await?;
        for artifact in &index.manifest.artifacts {
            if !seen_names.insert(artifact.file_name.clone()) || artifact.file_name.is_empty() || artifact.file_name.contains("..")
                || !artifact.file_name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
                || artifact.sha256.len() != 64 || !artifact.sha256.bytes().all(|b| b.is_ascii_hexdigit()) { return Ok(false); }
            let response = client.get(format!("{}/v1/cache/{}", remote.base_url, artifact.sha256)).bearer_auth(&remote.token).send().await?;
            if !response.status().is_success() { return Ok(false); }
            let bytes = response.bytes().await?;
            if cache::hash_bytes(&bytes) != artifact.sha256 { return Ok(false); }
            tokio::fs::write(artifacts_dir.join(&artifact.file_name), &bytes).await?;
        }
        tokio::fs::write(entry.join("manifest.json"), serde_json::to_vec_pretty(&index.manifest)?).await?;
        Ok(true)
    }

    async fn publish_remote_cache(&self, manifest: &BuildManifest, entry: &Path) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let Some(remote) = &self.remote_cache else { return Ok(()); };
        let client = cache::remote_cache_client(&remote.base_url)?;
        for artifact in &manifest.artifacts {
            let bytes = tokio::fs::read(entry.join("artifacts").join(&artifact.file_name)).await?;
            if cache::hash_bytes(&bytes) != artifact.sha256 { return Err("Local artifact cache failed verification before remote publish".into()); }
            client.put(format!("{}/v1/cache/{}", remote.base_url, artifact.sha256)).bearer_auth(&remote.token).body(bytes).send().await?.error_for_status()?;
        }
        let index = crate::cache::RemoteCacheIndex { schema_version: 1, build_key: manifest.build_key.clone(), manifest: manifest.clone() };
        client.put(format!("{}/v1/cache/index/{}", remote.base_url, manifest.build_key)).bearer_auth(&remote.token)
            .json(&index).send().await?.error_for_status()?;
        Ok(())
    }

    /// Execute a validated build DAG in deterministic scheduling waves. Up to
    /// four independent nodes run concurrently; each node sees outputs
    /// materialized by its dependencies in a private staged workspace. A failed
    /// node stops downstream execution.
    pub async fn execute_graph(&self, base: &CloudBuildConfig, graph: &crate::build_graph::BuildGraph)
        -> Result<BuildResult, Box<dyn std::error::Error + Send + Sync>> {
        self.execute_graph_with_log_sender(base, graph, None).await
    }

    pub async fn execute_graph_with_log_sender(&self, base: &CloudBuildConfig, graph: &crate::build_graph::BuildGraph,
        log_sender: Option<mpsc::UnboundedSender<String>>) -> Result<BuildResult, Box<dyn std::error::Error + Send + Sync>> {
        graph.validate().map_err(|e| format!("Invalid build graph: {e}"))?;
        let levels = graph.execution_levels().map_err(|e| format!("Invalid build graph: {e}"))?;
        let started = Instant::now();
        // Keep generated graph outputs out of the user's source tree.
        let graph_workspace = tempfile::tempdir()?;
        copy_project(&base.source_path, graph_workspace.path())?;
        let graph_root = graph_workspace.path().to_path_buf();
        let mut all_artifacts = Vec::new();
        let mut logs = String::new();
        let mut diagnostics = Vec::new();
        let graph_fingerprint = cache::hash_bytes(&serde_json::to_vec(graph)?);
        let mut keys = vec![format!("graph:{graph_fingerprint}")];
        let mut toolchains = Vec::new();
        let mut cache_hit = true;
        let node_slots = std::sync::Arc::new(tokio::sync::Semaphore::new(4));
        for level in levels {
            let mut tasks = tokio::task::JoinSet::new();
            for node_id in &level {
                let node = graph.nodes.iter().find(|n| &n.id == node_id).ok_or("Graph node disappeared")?;
                for input in &node.inputs {
                    let path = graph_root.join(input);
                    if !path.is_file() && !path.is_dir() { return Err(format!("Graph node {} input is missing: {input}", node.id).into()); }
                }
                let mut config = base.clone();
                config.language_plugin = node.language.clone();
                config.target_architecture = node.target.clone();
                config.optimization_level = node.optimization;
                config.environment.extend(node.environment.clone());
                let inputs = node.inputs.clone();
                let source_root = graph_root.clone();
                let executor = self.clone();
                let node_log_sender = log_sender.clone();
                let slots = node_slots.clone();
                let id = node.id.clone();
                tasks.spawn(async move {
                    let result: Result<BuildResult, Box<dyn std::error::Error + Send + Sync>> = async {
                        let _permit = slots.acquire_owned().await.map_err(|_| std::io::Error::other("graph node semaphore closed"))?;
                        let staged = tempfile::tempdir()?;
                        stage_graph_inputs(&source_root, &inputs, staged.path())?;
                        config.source_path = staged.path().to_path_buf();
                        executor.execute_with_log_sender(&config, node_log_sender).await
                    }.await;
                    (id, result)
                });
            }
            let mut completed = Vec::new();
            let mut wave_failed = false;
            while let Some(joined) = tasks.join_next().await {
                let (node_id, result) = match joined {
                    Ok(value) => value,
                    Err(error) => { wave_failed = true; logs.push_str(&format!("\nGraph task join error: {error}\n")); continue; }
                };
                let result = match result {
                    Ok(value) => value,
                    Err(error) => {
                        wave_failed = true;
                        logs.push_str(&format!("\n===== graph node {node_id} failed to execute =====\n{error}\n"));
                        continue;
                    }
                };
                logs.push_str(&format!("\n===== graph node {} =====\n{}\n", node_id, result.logs));
                diagnostics.extend(result.diagnostics.clone());
                keys.push(format!("{node_id}:{}", result.build_key));
                toolchains.push(format!("{}:{}", node_id, result.toolchain));
                cache_hit &= result.cache_hit;
                if !result.success { wave_failed = true; }
                completed.push((node_id, result));
            }
            if wave_failed {
                keys.sort();
                toolchains.sort();
                return Ok(BuildResult { success: false, artifacts: all_artifacts, artifact_path: None, artifact_sha256: None,
                    cache_hit: false, build_key: cache::hash_bytes(keys.join("\n").as_bytes()), logs, diagnostics,
                    execution_time_ms: started.elapsed().as_millis() as u64, toolchain: toolchains.join("; ") });
            }
            // Materialize this wave's outputs only after all peers finish, so
            // independent nodes cannot observe partially written peer outputs.
            completed.sort_by(|a, b| a.0.cmp(&b.0));
            for (node_id, result) in completed {
                let node = graph.nodes.iter().find(|n| n.id == node_id).ok_or("Graph node disappeared")?;
                if !node.outputs.is_empty() {
                    if result.artifacts.is_empty() { return Err(format!("Graph node {} declared outputs but produced no artifacts", node.id).into()); }
                    for (index, output) in node.outputs.iter().enumerate() {
                        let source = result.artifacts.iter().find(|a| a.name == output.name)
                            .or_else(|| result.artifacts.get(index))
                            .or_else(|| if result.artifacts.len() == 1 { result.artifacts.first() } else { None });
                        let Some(source) = source else { if output.required { return Err(format!("Required graph output {} was not produced", output.name).into()); } else { continue; } };
                        let destination = crate::build_graph::BuildGraph::prepare_output_path(&graph_root, &output.path)
                            .map_err(|e| format!("Unsafe graph output {}: {e}", output.name))?;
                        fs::copy(&source.path, &destination)?;
                    }
                    graph.resolve_outputs(&node.id, &graph_root).map_err(|e| format!("Graph output validation failed for {}: {e}", node.id))?;
                }
                all_artifacts.extend(result.artifacts);
            }
        }
        keys.sort();
        toolchains.sort();
        let first = all_artifacts.first();
        Ok(BuildResult { success: true, artifact_path: first.map(|a| a.path.clone()), artifact_sha256: first.map(|a| a.sha256.clone()),
            artifacts: all_artifacts, cache_hit, build_key: cache::hash_bytes(keys.join("\n").as_bytes()), logs, diagnostics,
            execution_time_ms: started.elapsed().as_millis() as u64, toolchain: toolchains.join("; ") })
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
        let mut effective_environment = if config.sandbox.enabled { std::collections::BTreeMap::new() } else { host_build_environment() };
        effective_environment.extend(config.environment.clone());
        effective_environment.insert("LC_ALL".into(), "C".into());
        effective_environment.insert("LANG".into(), "C".into());
        let source_hash = cache::source_tree_hash(&config.source_path)?;
        let key_material = format!(
            "csquared-cloud-build-v3\n{}\n{}\n{}\n{}\n{}",
            source_hash, config.target_architecture, config.language_plugin.to_ascii_lowercase(),
            config.optimization_level, version
        ) + &serde_json::to_string(&effective_environment).unwrap_or_default()
          + &serde_json::to_string(&config.artifact_targets).unwrap_or_default()
          + &serde_json::to_string(&config.sandbox).unwrap_or_default();
        let build_key = cache::hash_bytes(key_material.as_bytes());
        let entry = cache::cache_entry(&self.cache_dir, &build_key);
        let artifact_instance = uuid::Uuid::new_v4().simple().to_string();
        fs::create_dir_all(&entry)?;
        fs::write(entry.join(".last-used"), unix_timestamp_seconds().to_string())?;
        let cached_manifest = entry.join("manifest.json");
        let mut restored_remote = false;
        if !cached_manifest.is_file() {
            restored_remote = self.restore_remote_cache(&build_key, &entry).await.unwrap_or(false);
        }

        if cached_manifest.is_file() {
            let manifest: BuildManifest = serde_json::from_slice(&fs::read(&cached_manifest)?)?;
            if manifest.schema_version == 3 && manifest.build_key == build_key && !manifest.artifacts.is_empty() {
                let mut artifacts = Vec::new();
                let mut valid = true;
                for item in &manifest.artifacts {
                    let cached = entry.join("artifacts").join(&item.file_name);
                    if !cached.is_file() || cache::hash_file(&cached)? != item.sha256 { valid = false; break; }
                    let destination = self.artifact_dir.join(format!("{}-{}-{}", &build_key[..16], artifact_instance, item.file_name));
                    fs::copy(&cached, &destination)?;
                    let durable = crate::artifact_store::ArtifactStore::open(self.artifact_dir.join("cas"))?;
                    let stored = durable.store_file(&cached)?;
                    if stored.sha256 != item.sha256 { return Err("Cached artifact disagrees with durable artifact store digest".into()); }
                    artifacts.push(BuildArtifact { name: item.name.clone(), path: destination, sha256: item.sha256.clone() });
                }
                if valid && !artifacts.is_empty() {
                    let _ = fs::write(entry.join(".last-used"), format!("{}", unix_timestamp_seconds()));
                    if !restored_remote { let _ = self.publish_remote_cache(&manifest, &entry).await; }
                    let first = &artifacts[0];
                    return Ok(BuildResult { success: true, artifact_path: Some(first.path.clone()), artifact_sha256: Some(first.sha256.clone()),
                        artifacts, cache_hit: true, build_key, logs: "Build cache hit; all artifact hashes verified.".into(),
                        diagnostics: vec![], execution_time_ms: started.elapsed().as_millis() as u64, toolchain: format!("{tool} ({version})") });
                }
            }
        }

        let workspace = tempfile::tempdir()?;
        copy_project(&config.source_path, workspace.path())?;
        let dependency_resolution = crate::dependency::resolve_locked(&config.language_plugin, workspace.path(), &config.target_architecture, &effective_environment)
            .map_err(|e| format!("Dependency resolution failed: {e}"))?;
        let output = workspace.path().join(artifact_filename(&config.language_plugin));
        let (program, args) = build_command(config, workspace.path(), &output, &dependency_resolution)?;
        if config.language_plugin.eq_ignore_ascii_case("rust") && config.optimization_level > 0 {
            effective_environment.insert("CARGO_PROFILE_RELEASE_OPT_LEVEL".into(), config.optimization_level.to_string());
        }
        if config.sandbox.vm_isolation && !config.sandbox.enabled { return Err("VM isolation requires sandbox.enabled=true".into()); }
        crate::sandbox::verify_vm_runtime(&config.sandbox).await.map_err(|e| format!("VM isolation preflight failed: {e}"))?;
        crate::sandbox::apply_disk_quota(workspace.path(), &config.sandbox).await.map_err(|e| format!("Disk quota setup failed: {e}"))?;
        let command_spec = match crate::sandbox::wrap_in_container(&program, &args, workspace.path(), &config.sandbox, &effective_environment) {
            Ok(spec) => spec,
            Err(error) => { crate::sandbox::release_disk_quota(workspace.path(), &config.sandbox).await; return Err(format!("Sandbox policy error: {error}").into()); }
        };
        let mut command = Command::new(&command_spec.program);
        if !config.sandbox.enabled { command.env_clear(); }
        command.args(&command_spec.args).current_dir(if config.sandbox.enabled { std::env::temp_dir() } else { workspace.path().to_path_buf() })
            .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped())
            .kill_on_drop(true);
        for (key, value) in &effective_environment { command.env(key, value); }

        let seconds = config.timeout_seconds.unwrap_or(self.default_timeout_seconds).max(1);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => { crate::sandbox::release_disk_quota(workspace.path(), &config.sandbox).await; return Ok(failure(build_key, format!("Could not start {}: {error}", command_spec.program), started, format!("{tool} ({version})"))); },
        };
        let Some(stdout_pipe) = child.stdout.take() else {
            let _ = child.kill().await;
            if let Some((program, args)) = &command_spec.cleanup { let _ = Command::new(program).args(args).output().await; }
            crate::sandbox::release_disk_quota(workspace.path(), &config.sandbox).await;
            return Err("Could not capture compiler stdout".into());
        };
        let Some(stderr_pipe) = child.stderr.take() else {
            let _ = child.kill().await;
            if let Some((program, args)) = &command_spec.cleanup { let _ = Command::new(program).args(args).output().await; }
            crate::sandbox::release_disk_quota(workspace.path(), &config.sandbox).await;
            return Err("Could not capture compiler stderr".into());
        };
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
            Ok(Err(error)) => {
                let _ = child.kill().await;
                if let Some((program, args)) = &command_spec.cleanup { let _ = Command::new(program).args(args).output().await; }
                stdout_task.abort(); stderr_task.abort();
                crate::sandbox::release_disk_quota(workspace.path(), &config.sandbox).await;
                return Err(Box::new(error));
            },
            Err(_) => {
                let _ = child.kill().await;
                if let Some((cleanup_program, cleanup_args)) = &command_spec.cleanup {
                    let _ = Command::new(cleanup_program).args(cleanup_args).output().await;
                }
                stdout_task.abort(); stderr_task.abort();
                crate::sandbox::release_disk_quota(workspace.path(), &config.sandbox).await;
                return Ok(failure(build_key, format!("Build timed out after {seconds} seconds; the worker terminated the container/process."), started, format!("{tool} ({version})")));
            }
        };
        crate::sandbox::release_disk_quota(workspace.path(), &config.sandbox).await;
        let _ = stdout_task.await;
        let _ = stderr_task.await;
        let logs = format!("command: {} {}\nexit: {}\n\nstdout:\n{}\nstderr:\n{}",
            command_spec.program, command_spec.args.join(" "), exit_status, stdout, stderr);
        let diagnostics = parse_diagnostics(&stderr);

        let produced_artifacts = if config.language_plugin.eq_ignore_ascii_case("rust") {
            find_rust_artifacts(&stdout, workspace.path(), &config.artifact_targets)
        } else if config.language_plugin.eq_ignore_ascii_case("swift") && workspace.path().join("Package.swift").is_file() {
            find_swift_package_artifacts(workspace.path())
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
            let durable = crate::artifact_store::ArtifactStore::open(self.artifact_dir.join("cas"))?;
            let stored = durable.store_file(source)?;
            if stored.sha256 != sha256 { return Err("Artifact changed while publishing to durable artifact store".into()); }
            let destination = self.artifact_dir.join(format!("{}-{}-{}", &build_key[..16], artifact_instance, file_name));
            fs::copy(source, &destination)?;
            artifact_infos.push(BuildArtifact { name: name.clone(), path: destination, sha256: sha256.clone() });
            artifact_manifests.push(ArtifactManifest { name: name.clone(), file_name, sha256 });
        }
        let first = artifact_infos.first().ok_or("No artifacts were copied")?;
        let manifest = BuildManifest {
            schema_version: 3, build_key: build_key.clone(),
            target_architecture: config.target_architecture.clone(),
            language_plugin: config.language_plugin.clone(),
            optimization_level: config.optimization_level,
            toolchain: format!("{tool} ({version})"), artifact_sha256: first.sha256.clone(),
            artifacts: artifact_manifests,
        };
        fs::write(entry.join("manifest.json"), serde_json::to_vec_pretty(&manifest)?)?;
        fs::write(entry.join(".last-used"), unix_timestamp_seconds().to_string())?;
        let mut remote_cache_warning = String::new();
        if let Err(error) = self.publish_remote_cache(&manifest, &entry).await {
            remote_cache_warning = format!("\nRemote cache publish skipped: {error}");
        }
        let mut dependencies = dependency_resolution.dependencies.clone();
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
            artifacts: artifact_infos, cache_hit: false, build_key, logs: format!("{logs}{remote_cache_warning}"), diagnostics,
            execution_time_ms: started.elapsed().as_millis() as u64,
            toolchain: format!("{tool} ({version})"),
        })
    }
}

fn unix_timestamp_seconds() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn host_build_environment() -> std::collections::BTreeMap<String, String> {
    const ALLOWED: &[&str] = &[
        "PATH", "HOME", "USERPROFILE", "CARGO_HOME", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN", "TMP", "TEMP", "TMPDIR",
        "SYSTEMROOT", "WINDIR", "PATHEXT", "SDKROOT", "MACOSX_DEPLOYMENT_TARGET",
        "CC", "CXX", "CFLAGS", "CXXFLAGS", "CPPFLAGS", "LDFLAGS", "PKG_CONFIG_PATH",
        "CMAKE_PREFIX_PATH", "RUSTFLAGS", "SWIFT_EXEC", "VCPKG_ROOT", "VCPKG_DEFAULT_TRIPLET",
    ];
    ALLOWED.iter().filter_map(|key| std::env::var(key).ok().map(|value| ((*key).to_string(), value))).collect()
}

fn artifact_filename(language: &str) -> &'static str {
    if language.eq_ignore_ascii_case("rust") { "CSQUARED_build_artifact.bin" }
    else if cfg!(target_os = "windows") { "CSQUARED_build.dll" }
    else if cfg!(target_os = "macos") { "libCSQUARED_build.dylib" }
    else { "libCSQUARED_build.so" }
}

fn find_swift_package_artifacts(workspace: &Path) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    let build = workspace.join(".build");
    if let Ok(entries) = walkdir::WalkDir::new(build).follow_links(false).into_iter().collect::<Result<Vec<_>, _>>() {
        for entry in entries {
            if !entry.file_type().is_file() { continue; }
            let ext = entry.path().extension().and_then(|v| v.to_str()).unwrap_or("");
            let executable = {
                #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; entry.metadata().map(|m| m.permissions().mode() & 0o111 != 0).unwrap_or(false) }
                #[cfg(not(unix))] { ext.eq_ignore_ascii_case("exe") }
            };
            if matches!(ext, "so" | "dylib" | "dll" | "a" | "exe") || ext.is_empty() && executable {
                let name = entry.path().file_stem().and_then(|v| v.to_str()).unwrap_or("swift-artifact").to_string();
                found.push((name, entry.path().to_path_buf()));
            }
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found.dedup_by(|a, b| a.0 == b.0);
    found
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
        "c" => "clang", "cpp" | "c++" => "clang++", "rust" => "cargo", "swift" => "swift",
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
    let mut version = text.lines().next().unwrap_or("unknown version").trim().to_string();
    if language.eq_ignore_ascii_case("rust") {
        let rustc = Command::new("rustc").arg("--version").output().await
            .map_err(|e| format!("Required Rust compiler 'rustc' is unavailable: {e}"))?;
        if !rustc.status.success() { return Err("Could not query rustc version".into()); }
        version.push_str("; ");
        version.push_str(String::from_utf8_lossy(&rustc.stdout).trim());
    }
    Ok((name.into(), version))
}

fn build_command(config: &CloudBuildConfig, root: &Path, output: &Path, dependency_resolution: &crate::dependency::DependencyResolution)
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
            for dir in &dependency_resolution.include_dirs { args.push("-I".into()); args.push(dir.to_string_lossy().to_string()); }
            for dir in &dependency_resolution.library_dirs { args.push("-L".into()); args.push(dir.to_string_lossy().to_string()); }
            let mut linked_inputs = Vec::new();
            for entry in walkdir::WalkDir::new(root).follow_links(false) {
                let entry = entry?;
                let relative = entry.path().strip_prefix(root).unwrap_or(entry.path());
                let in_dependency_store = relative.components().any(|c| matches!(c.as_os_str().to_str(), Some("vcpkg_installed" | ".build" | "target" | ".swiftpm")));
                if !in_dependency_store && entry.file_type().is_file()
                    && entry.path().extension().and_then(|v| v.to_str()).map(|v| matches!(v, "a" | "so" | "dylib" | "lib")).unwrap_or(false) {
                    linked_inputs.push(entry.path().to_string_lossy().to_string());
                }
            }
            linked_inputs.sort();
            args.extend(sources);
            args.extend(linked_inputs);
            Ok((compiler.into(), args))
        }
        "swift" if root.join("Package.swift").is_file() => {
            let configuration = if config.optimization_level == 0 { "debug" } else { "release" };
            Ok(("swift".into(), vec!["build".into(), "--package-path".into(), root.to_string_lossy().to_string(),
                "--configuration".into(), configuration.into(), "--triple".into(), target,
                "--disable-automatic-resolution".into(), "-v".into()]))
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
            let mut args = vec!["build".into(), "--manifest-path".into(), manifest.to_string_lossy().to_string(), "--locked".into(), "--offline".into()];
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

fn stage_graph_inputs(source: &Path, inputs: &[String], destination: &Path) -> std::io::Result<()> {
    if inputs.is_empty() { return copy_project(source, destination); }
    let mut selected = inputs.to_vec();
    // Build-system manifests and offline dependency stores are implicit inputs
    // so graph nodes remain reproducible even when users list only source files.
    for implicit in ["Cargo.toml", "Cargo.lock", "Package.swift", "Package.resolved", "vcpkg.json", "vcpkg-lock.json", "vcpkg_installed", ".swiftpm", ".build"] {
        if source.join(implicit).exists() && !selected.iter().any(|p| p == implicit || p.starts_with(&format!("{implicit}/"))) {
            selected.push(implicit.to_string());
        }
    }
    for input in &selected {
        let relative = Path::new(input);
        if relative.is_absolute() || relative.components().any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::CurDir | std::path::Component::Prefix(_))) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("unsafe graph input path: {input}")));
        }
        let canonical_source = fs::canonicalize(source)?;
        let from = source.join(relative);
        let mut ancestor = source.to_path_buf();
        let components: Vec<_> = relative.components().collect();
        for component in components.iter().take(components.len().saturating_sub(1)) {
            ancestor.push(component.as_os_str());
            if fs::symlink_metadata(&ancestor)?.file_type().is_symlink() {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "symlink graph input ancestors are not permitted"));
            }
        }
        let canonical_from = fs::canonicalize(&from)?;
        if !canonical_from.starts_with(&canonical_source) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "graph input escapes the source root"));
        }
        let metadata = fs::symlink_metadata(&from)?;
        if metadata.file_type().is_symlink() { return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "symlink graph inputs are not permitted")); }
        let to = destination.join(relative);
        if metadata.is_dir() {
            for entry in walkdir::WalkDir::new(&from).follow_links(false) {
                let entry = entry.map_err(std::io::Error::other)?;
                if entry.file_type().is_symlink() { return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "symlink graph inputs are not permitted")); }
                let rel = entry.path().strip_prefix(source).map_err(std::io::Error::other)?;
                if rel.components().any(|c| matches!(c.as_os_str().to_str(), Some(".git" | "target" | ".csquared-cache"))) { continue; }
                let target = destination.join(rel);
                if entry.file_type().is_dir() { fs::create_dir_all(&target)?; }
                else if entry.file_type().is_file() {
                    if let Some(parent) = target.parent() { fs::create_dir_all(parent)?; }
                    fs::copy(entry.path(), target)?;
                }
            }
        } else if metadata.is_file() {
            if let Some(parent) = to.parent() { fs::create_dir_all(parent)?; }
            fs::copy(from, to)?;
        } else { return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("unsupported graph input type: {input}"))); }
    }
    Ok(())
}

fn copy_project(source: &Path, destination: &Path) -> std::io::Result<()> {
    for entry in walkdir::WalkDir::new(source).follow_links(false) {
        let entry = entry.map_err(std::io::Error::other)?;
        let relative = entry.path().strip_prefix(source).map_err(std::io::Error::other)?;
        if relative.components().any(|c| matches!(c.as_os_str().to_str(), Some(".git" | "target" | ".csquared-cache"))) { continue; }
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
