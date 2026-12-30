//! Safe source packaging for worker transport. Packages are uncompressed tar
//! streams; transport TLS provides compression-independent confidentiality.
use std::{fs, io::{Cursor, Read}, path::{Component, Path}};
use tar::{Archive, Builder, Header};
use crate::CloudBuildConfig;

pub fn pack_project(config: &CloudBuildConfig) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
    pack_project_internal(config, None)
}

pub fn pack_project_with_graph(config: &CloudBuildConfig, graph: &crate::build_graph::BuildGraph) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
    graph.validate().map_err(|e| format!("Invalid build graph: {e}"))?;
    pack_project_internal(config, Some(graph))
}

fn pack_project_internal(config: &CloudBuildConfig, graph: Option<&crate::build_graph::BuildGraph>) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
    config.validate().map_err(|e| format!("Invalid build request: {e}"))?;
    let mut bytes = Vec::new();
    {
        let mut tar = Builder::new(&mut bytes);
        // The source path is a coordinator-local temporary directory and must
        // not affect package identity or idempotency across coordinator restarts.
        let mut portable_config = config.clone();
        portable_config.source_path = Path::new("source").to_path_buf();
        let request = serde_json::to_vec(&portable_config)?;
        append_bytes(&mut tar, "build-request.json", &request)?;
        if let Some(graph) = graph { append_bytes(&mut tar, "build-graph.json", &serde_json::to_vec(graph)?)?; }
        let mut entries = Vec::new();
        for entry in walkdir::WalkDir::new(&config.source_path).follow_links(false) {
            let entry = entry?;
            let relative = entry.path().strip_prefix(&config.source_path)?;
            if relative.as_os_str().is_empty() { continue; }
            if relative.components().any(|c| matches!(c.as_os_str().to_str(), Some(".git" | "target" | ".csquared-cache"))) { continue; }
            if entry.file_type().is_symlink() { return Err(format!("Symlink not permitted in source package: {}", entry.path().display()).into()); }
            if entry.file_type().is_dir() || entry.file_type().is_file() { entries.push((entry.path().to_path_buf(), relative.to_path_buf(), entry.file_type().is_dir())); }
        }
        entries.sort_by(|a, b| a.1.cmp(&b.1));
        for (source, relative, is_dir) in entries {
            let name = Path::new("source").join(relative);
            if is_dir { append_directory(&mut tar, &name)?; }
            else { append_file(&mut tar, &source, &name)?; }
        }
        tar.finish()?;
    }
    Ok(bytes)
}

pub fn unpack_project(bytes: &[u8], destination: &Path) -> Result<CloudBuildConfig, Box<dyn std::error::Error + Send + Sync>> {
    Ok(unpack_project_with_graph(bytes, destination)?.0)
}

pub fn unpack_project_with_graph(bytes: &[u8], destination: &Path) -> Result<(CloudBuildConfig, Option<crate::build_graph::BuildGraph>), Box<dyn std::error::Error + Send + Sync>> {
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
    let graph_path = destination.join("build-graph.json");
    let graph = if graph_path.is_file() {
        let graph: crate::build_graph::BuildGraph = serde_json::from_slice(&fs::read(graph_path)?)?;
        graph.validate().map_err(|e| format!("Invalid packaged build graph: {e}"))?;
        Some(graph)
    } else { None };
    let mut request = Vec::new();
    fs::File::open(request_path)?.read_to_end(&mut request)?;
    let mut config: CloudBuildConfig = serde_json::from_slice(&request)?;
    config.source_path = destination.join("source");
    config.validate().map_err(|e| format!("Invalid packaged build request: {e}"))?;
    Ok((config, graph))
}

fn validate_archive_path(path: &Path) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if path.is_absolute() || path.to_string_lossy().contains('\\') || path.to_string_lossy().contains(':')
        || path.components().any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_))) {
        return Err(format!("Unsafe path in source package: {}", path.display()).into());
    }
    Ok(())
}

fn append_directory<W: std::io::Write>(tar: &mut Builder<W>, name: &Path) -> std::io::Result<()> {
    let mut header = Header::new_gnu();
    header.set_entry_type(tar::EntryType::Directory);
    header.set_size(0);
    header.set_mode(0o755);
    header.set_mtime(0);
    header.set_uid(0);
    header.set_gid(0);
    header.set_path(name)?;
    header.set_cksum();
    tar.append(&header, Cursor::new(Vec::<u8>::new()))
}

fn append_file<W: std::io::Write>(tar: &mut Builder<W>, source: &Path, name: &Path) -> std::io::Result<()> {
    let metadata = fs::metadata(source)?;
    let mut header = Header::new_gnu();
    header.set_size(metadata.len());
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o777
    };
    #[cfg(not(unix))]
    let mode = 0o644;
    header.set_mode(mode);
    header.set_mtime(0);
    header.set_uid(0);
    header.set_gid(0);
    header.set_path(name)?;
    header.set_cksum();
    tar.append(&header, fs::File::open(source)?)
}

fn append_bytes<W: std::io::Write>(tar: &mut Builder<W>, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    let mut header = Header::new_gnu();
    header.set_size(bytes.len() as u64);
    header.set_mode(0o600);
    header.set_mtime(0);
    header.set_uid(0);
    header.set_gid(0);
    header.set_cksum();
    tar.append_data(&mut header, name, Cursor::new(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_package_is_stable_across_different_local_source_paths() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        std::fs::write(first.path().join("input.c"), b"int main(void) { return 0; }\n").unwrap();
        std::fs::write(second.path().join("input.c"), b"int main(void) { return 0; }\n").unwrap();
        let make_config = |source_path: &Path| CloudBuildConfig {
            target_architecture: "x86_64-unknown-linux-gnu".into(),
            language_plugin: "c".into(), source_path: source_path.to_path_buf(),
            optimization_level: 0, timeout_seconds: None, environment: Default::default(),
            sandbox: Default::default(), artifact_targets: Vec::new(),
        };
        let a = pack_project(&make_config(first.path())).unwrap();
        let b = pack_project(&make_config(second.path())).unwrap();
        assert_eq!(crate::cache::hash_bytes(&a), crate::cache::hash_bytes(&b));
    }
}
