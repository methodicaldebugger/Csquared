use sha2::{Digest, Sha256};
use std::{fs, io, path::{Path, PathBuf}};
use walkdir::WalkDir;

/// Hashes every regular input file in stable relative-path order. Symlinks are
/// rejected rather than followed, preventing a project from hashing files
/// outside its declared root.
pub fn source_tree_hash(root: &Path) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    let mut entries = Vec::new();
    for entry in WalkDir::new(root).follow_links(false).into_iter() {
        let entry = entry?;
        let rel = entry.path().strip_prefix(root)?;
        if rel.components().any(|c| matches!(c.as_os_str().to_str(), Some(".git" | "target" | ".csquared-cache"))) {
            continue;
        }
        if entry.file_type().is_symlink() {
            return Err(format!("Symlinks are not allowed in build inputs: {}", entry.path().display()).into());
        }
        if entry.file_type().is_file() {
            entries.push((rel.to_path_buf(), entry.path().to_path_buf()));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = Sha256::new();
    for (relative, path) in entries {
        let name = relative.to_string_lossy().replace('\\', "/");
        hasher.update((name.len() as u64).to_le_bytes());
        hasher.update(name.as_bytes());
        let bytes = fs::read(path)?;
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

pub fn hash_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn hash_file(path: &Path) -> io::Result<String> {
    Ok(hash_bytes(&fs::read(path)?))
}

pub fn cache_entry(cache_root: &Path, key: &str) -> PathBuf {
    cache_root.join(key)
}


#[derive(Clone, Debug)]
pub struct RemoteCacheConfig { pub base_url: String, pub token: String }

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RemoteCacheIndex {
    pub schema_version: u32,
    pub build_key: String,
    pub manifest: crate::BuildManifest,
}


pub fn remote_cache_client(value: &str) -> Result<reqwest::Client, Box<dyn std::error::Error + Send + Sync>> {
    let parsed = reqwest::Url::parse(value)?;
    let local_http = parsed.scheme() == "http" && matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "::1"));
    if parsed.scheme() != "https" && !local_http {
        return Err("Remote cache URLs must use HTTPS (HTTP is allowed only for loopback testing)".into());
    }
    Ok(reqwest::Client::builder().https_only(!local_http).build()?)
}
