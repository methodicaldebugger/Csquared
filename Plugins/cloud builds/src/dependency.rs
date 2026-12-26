//! Locked, offline dependency discovery for build inputs.
//!
//! Dependency acquisition is intentionally not performed by a worker at build
//! time: network access is disabled in the sandbox. C/C++ packages must be
//! pre-populated by the pinned toolchain image (vcpkg manifest mode), SwiftPM
//! must have a committed Package.resolved, and Cargo runs --locked --offline.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::{Path, PathBuf}};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DependencyResolution {
    pub manager: String,
    pub lockfile: Option<String>,
    pub dependencies: BTreeMap<String, String>,
    pub include_dirs: Vec<PathBuf>,
    pub library_dirs: Vec<PathBuf>,
    pub swift_package: bool,
}

pub fn resolve_locked(language: &str, root: &Path, target: &str, environment: &BTreeMap<String, String>) -> Result<DependencyResolution, String> {
    match language.to_ascii_lowercase().as_str() {
        "rust" => {
            let manifest = root.join("Cargo.toml");
            if !manifest.is_file() { return Err("Rust project must contain Cargo.toml".into()); }
            let lock = root.join("Cargo.lock");
            if !lock.is_file() { return Err("Reproducible Rust builds require a committed Cargo.lock; generate it locally and commit it".into()); }
            let text = std::fs::read_to_string(&lock).map_err(|e| e.to_string())?;
            let parsed: toml::Value = toml::from_str(&text).map_err(|e| format!("Invalid Cargo.lock: {e}"))?;
            let mut dependencies = BTreeMap::new();
            if let Some(packages) = parsed.get("package").and_then(toml::Value::as_array) {
                for p in packages {
                    if let (Some(n), Some(v)) = (p.get("name").and_then(toml::Value::as_str), p.get("version").and_then(toml::Value::as_str)) {
                        dependencies.insert(format!("{n}@{v}"), p.get("checksum").and_then(toml::Value::as_str).unwrap_or("source-pinned").to_string());
                    }
                }
            }
            Ok(DependencyResolution { manager: "cargo".into(), lockfile: Some("Cargo.lock".into()), dependencies, ..Default::default() })
        }
        "c" | "cpp" | "c++" => {
            let manifest = root.join("vcpkg.json");
            if !manifest.is_file() { return Ok(DependencyResolution { manager: "vendored/system".into(), ..Default::default() }); }
            let lock = root.join("vcpkg-lock.json");
            if !lock.is_file() { return Err("vcpkg.json requires a committed vcpkg-lock.json for reproducible builds".into()); }
            let parsed: serde_json::Value = serde_json::from_slice(&std::fs::read(&manifest).map_err(|e| e.to_string())?).map_err(|e| format!("Invalid vcpkg.json: {e}"))?;
            let lock_json: serde_json::Value = serde_json::from_slice(&std::fs::read(&lock).map_err(|e| e.to_string())?).map_err(|e| format!("Invalid vcpkg-lock.json: {e}"))?;
            let deps = parsed.get("dependencies").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            let locked = lock_json.get("dependencies").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            let mut locked_versions = BTreeMap::new();
            for item in locked {
                if let Some(name) = item.get("name").and_then(|v| v.as_str()) {
                    let version = item.get("version").and_then(|v| v.as_str()).unwrap_or("locked");
                    let port_version = item.get("port-version").and_then(|v| v.as_u64()).unwrap_or(0);
                    locked_versions.insert(name.to_string(), format!("{version}#{port_version}"));
                }
            }
            let mut dependencies = BTreeMap::new();
            for dep in deps {
                if let Some(name) = dep.as_str().or_else(|| dep.get("name").and_then(|v| v.as_str())) {
                    let version = locked_versions.get(name).ok_or_else(|| format!("vcpkg-lock.json does not contain declared dependency '{name}'"))?;
                    dependencies.insert(name.to_string(), version.clone());
                }
            }
            // vcpkg triplets are not identical to Rust/LLVM target triples. Require
            // an explicit mapping when the standard directory is not present.
            let triplet = environment.get("VCPKG_DEFAULT_TRIPLET").cloned().unwrap_or_else(|| infer_vcpkg_triplet(target));
            let installed = root.join("vcpkg_installed").join(&triplet);
            if !installed.is_dir() {
                return Err(format!("Locked vcpkg dependencies are declared, but vcpkg_installed/{triplet} is absent. Preinstall them in the pinned worker image with vcpkg install --triplet {triplet}; builds never resolve packages over the network."));
            }
            dependencies.insert("vcpkg-lock.json.sha256".into(), crate::cache::hash_file(&lock).map_err(|e| e.to_string())?);
            Ok(DependencyResolution { manager: "vcpkg-manifest-mode-offline".into(), lockfile: Some("vcpkg-lock.json".into()), dependencies,
                include_dirs: vec![installed.join("include")], library_dirs: vec![installed.join("lib")], ..Default::default() })
        }
        "swift" => {
            let package = root.join("Package.swift");
            if !package.is_file() { return Ok(DependencyResolution { manager: "swiftc-direct".into(), ..Default::default() }); }
            let lock = [root.join("Package.resolved"), root.join(".swiftpm/configuration/Package.resolved")].into_iter().find(|p| p.is_file());
            let source = std::fs::read_to_string(&package).map_err(|e| e.to_string())?;
            let has_packages = source.contains(".package(");
            if has_packages && lock.is_none() { return Err("Swift package dependencies require a committed Package.resolved; automatic network resolution is disabled on workers".into()); }
            let mut dependencies = BTreeMap::new();
            if let Some(path) = &lock {
                let parsed: serde_json::Value = serde_json::from_slice(&std::fs::read(path).map_err(|e| e.to_string())?).map_err(|e| format!("Invalid Package.resolved: {e}"))?;
                let pins = parsed.get("pins").and_then(|v| v.as_array())
                    .or_else(|| parsed.get("object").and_then(|v| v.get("pins")).and_then(|v| v.as_array()));
                let pins = pins.ok_or("Package.resolved does not contain a valid pins array")?;
                if has_packages && pins.is_empty() { return Err("Package.swift declares dependencies but Package.resolved contains no pins".into()); }
                for pin in pins {
                    let identity = pin.get("identity").or_else(|| pin.get("package")).and_then(|v| v.as_str()).ok_or("Package.resolved pin is missing identity")?;
                    let location = pin.get("location").or_else(|| pin.get("repositoryURL")).and_then(|v| v.as_str()).ok_or_else(|| format!("Package.resolved pin '{identity}' is missing its source location"))?;
                    let state = pin.get("state").unwrap_or(pin);
                    let revision = state.get("revision").and_then(|v| v.as_str()).unwrap_or("");
                    let version = state.get("version").and_then(|v| v.as_str()).unwrap_or("branch-or-revision");
                    if revision.is_empty() && version == "branch-or-revision" {
                        return Err(format!("Package.resolved pin '{identity}' has neither a version nor a revision"));
                    }
                    dependencies.insert(identity.to_string(), format!("{location} {version} {revision}"));
                }
                dependencies.insert("Package.resolved.sha256".into(), crate::cache::hash_file(path).map_err(|e| e.to_string())?);
            }
            Ok(DependencyResolution { manager: "swift-package-manager-offline".into(), lockfile: lock.map(|p| p.strip_prefix(root).unwrap_or(&p).to_string_lossy().to_string()), dependencies, swift_package: true, ..Default::default() })
        }
        other => Err(format!("Unsupported dependency resolver language: {other}")),
    }
}

fn infer_vcpkg_triplet(target: &str) -> String {
    let t = target.to_ascii_lowercase();
    if t.contains("windows") { if t.starts_with("aarch64") { "arm64-windows".into() } else if t.starts_with("i686") || t.starts_with("i386") { "x86-windows".into() } else { "x64-windows".into() } }
    else if t.contains("apple") || t.contains("darwin") { if t.starts_with("aarch64") { "arm64-osx".into() } else { "x64-osx".into() } }
    else if t.starts_with("aarch64") { "arm64-linux".into() } else { "x64-linux".into() }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn c_project_without_manifest_uses_vendored_or_system_dependencies() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(resolve_locked("c", d.path(), "x86_64-unknown-linux-gnu", &BTreeMap::new()).unwrap().manager, "vendored/system");
    }
    #[test]
    fn rust_requires_lockfile() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("Cargo.toml"), "[package]\nname='x'\nversion='0.1.0'\nedition='2021'\n").unwrap();
        assert!(resolve_locked("rust", d.path(), "x86_64-unknown-linux-gnu", &BTreeMap::new()).is_err());
    }

    #[test]
    fn vcpkg_manifest_requires_every_direct_dependency_in_lockfile() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("vcpkg.json"), r#"{"name":"sample","version-string":"1","dependencies":["fmt"]}"#).unwrap();
        std::fs::write(d.path().join("vcpkg-lock.json"), r#"{"dependencies":[]}"#).unwrap();
        assert!(resolve_locked("cpp", d.path(), "x86_64-unknown-linux-gnu", &BTreeMap::new()).unwrap_err().contains("does not contain declared dependency"));
    }

    #[test]
    fn vcpkg_lock_and_preinstalled_triplet_are_required_and_reported() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("vcpkg.json"), r#"{"name":"sample","version-string":"1","dependencies":["fmt"]}"#).unwrap();
        std::fs::write(d.path().join("vcpkg-lock.json"), r#"{"dependencies":[{"name":"fmt","version":"10.2.1","port-version":0}]}"#).unwrap();
        let triplet = d.path().join("vcpkg_installed/x64-linux");
        std::fs::create_dir_all(triplet.join("include")).unwrap();
        std::fs::create_dir_all(triplet.join("lib")).unwrap();
        let resolved = resolve_locked("cpp", d.path(), "x86_64-unknown-linux-gnu", &BTreeMap::new()).unwrap();
        assert_eq!(resolved.dependencies.get("fmt").unwrap(), "10.2.1#0");
        assert_eq!(resolved.include_dirs, vec![triplet.join("include")]);
    }

    #[test]
    fn swift_package_dependencies_require_real_lock_pins() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("Package.swift"), "// swift-tools-version: 5.9\nlet package = Package(dependencies: [.package(url: \"https://example.invalid/a\", from: \"1.0.0\")])\n").unwrap();
        std::fs::write(d.path().join("Package.resolved"), r#"{"pins":[]}"#).unwrap();
        assert!(resolve_locked("swift", d.path(), "arm64-apple-macosx", &BTreeMap::new()).unwrap_err().contains("contains no pins"));
        std::fs::write(d.path().join("Package.resolved"), r#"{"pins":[{"identity":"a","location":"https://example.invalid/a","state":{"version":"1.2.3","revision":"abc"}}]}"#).unwrap();
        let resolved = resolve_locked("swift", d.path(), "arm64-apple-macosx", &BTreeMap::new()).unwrap();
        assert!(resolved.dependencies.contains_key("a"));
    }
}
