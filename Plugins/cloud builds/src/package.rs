//! Safe source packaging for worker transport. Packages are uncompressed tar
//! streams; transport TLS provides compression-independent confidentiality.
use std::{fs, io::{Cursor, Read}, path::{Component, Path}};
use tar::{Archive, Builder, Header};
use crate::CloudBuildConfig;

pub fn pack_project(config: &CloudBuildConfig) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
    config.validate().map_err(|e| format!("Invalid build request: {e}"))?;
    let mut bytes = Vec::new();
    {
        let mut tar = Builder::new(&mut bytes);
        let request = serde_json::to_vec(config)?;
        append_bytes(&mut tar, "build-request.json", &request)?;
        for entry in walkdir::WalkDir::new(&config.source_path).follow_links(false) {
            let entry = entry?;
            let relative = entry.path().strip_prefix(&config.source_path)?;
            if relative.as_os_str().is_empty() { continue; }
            if relative.components().any(|c| matches!(c.as_os_str().to_str(), Some(".git" | "target" | ".fusion-cache"))) { continue; }
            if entry.file_type().is_symlink() { return Err(format!("Symlink not permitted in source package: {}", entry.path().display()).into()); }
            let name = Path::new("source").join(relative);
            if entry.file_type().is_dir() {
                tar.append_dir(&name, entry.path())?;
            } else if entry.file_type().is_file() {
                tar.append_path_with_name(entry.path(), &name)?;
            }
        }
        tar.finish()?;
    }
    Ok(bytes)
}

pub fn unpack_project(bytes: &[u8], destination: &Path) -> Result<CloudBuildConfig, Box<dyn std::error::Error + Send + Sync>> {
    fs::create_dir_all(destination)?;
    let mut archive = Archive::new(Cursor::new(bytes));
    for item in archive.entries()? {
        let mut entry = item?;
        let path = entry.path()?.into_owned();
        validate_archive_path(&path)?;
        if entry.header().entry_type().is_symlink() || entry.header().entry_type().is_hard_link() {
            return Err("Source package contains a link entry".into());
        }
        let out = destination.join(&path);
        if entry.header().entry_type().is_dir() {
            fs::create_dir_all(&out)?;
        } else if entry.header().entry_type().is_file() {
            if let Some(parent) = out.parent() { fs::create_dir_all(parent)?; }
            let mut file = fs::File::create(&out)?;
            std::io::copy(&mut entry, &mut file)?;
        }
    }
    let request_path = destination.join("build-request.json");
    let mut request = Vec::new();
    fs::File::open(request_path)?.read_to_end(&mut request)?;
    let mut config: CloudBuildConfig = serde_json::from_slice(&request)?;
    config.source_path = destination.join("source");
    config.validate().map_err(|e| format!("Invalid packaged build request: {e}"))?;
    Ok(config)
}

fn validate_archive_path(path: &Path) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if path.is_absolute() || path.to_string_lossy().contains('\\') || path.to_string_lossy().contains(':')
        || path.components().any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_))) {
        return Err(format!("Unsafe path in source package: {}", path.display()).into());
    }
    Ok(())
}

fn append_bytes<W: std::io::Write>(tar: &mut Builder<W>, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    let mut header = Header::new_gnu();
    header.set_size(bytes.len() as u64);
    header.set_mode(0o600);
    header.set_cksum();
    tar.append_data(&mut header, name, Cursor::new(bytes))
}
