//! Durable, content-addressed storage for verified build artifacts.
//!
//! Objects are immutable and addressed by their SHA-256 digest. Publication is
//! staged in the destination directory and verified before the final rename.
use std::{fs, io::{Read}, path::{Path, PathBuf}};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct StoredArtifact {
    pub sha256: String,
    pub size_bytes: u64,
    pub object_path: PathBuf,
}

#[derive(Clone, Debug)]
pub struct ArtifactStore { root: PathBuf }

impl ArtifactStore {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let root = root.into();
        reject_symlink_components(&root)?;
        fs::create_dir_all(root.join("sha256"))?;
        let root = fs::canonicalize(root)?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path { &self.root }

    /// Copy a regular file into immutable CAS storage, verifying the bytes both
    /// before and after publication. Repeated publication of the same digest is
    /// idempotent; an existing corrupt object is an error, never overwritten.
    pub fn store_file(&self, source: &Path) -> Result<StoredArtifact, Box<dyn std::error::Error + Send + Sync>> {
        let metadata = fs::symlink_metadata(source)?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err("Artifact source must be a regular, non-symlink file".into());
        }
        let (digest, size) = hash_and_size(source)?;
        let destination = self.object_path(&digest)?;
        match fs::symlink_metadata(&destination) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_file() || !self.verify(&digest)? {
                    return Err("Existing content-addressed artifact is corrupt or unsafe".into());
                }
                return Ok(StoredArtifact { sha256: digest, size_bytes: size, object_path: destination });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            Err(error) => return Err(Box::new(error)),
        }
        let parent = destination.parent().ok_or("Artifact object path has no parent")?;
        fs::create_dir_all(parent)?;
        let temp = parent.join(format!(".{}.{}.tmp", &digest[..16], uuid::Uuid::new_v4().simple()));
        let result = (|| -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            let mut input = fs::File::open(source)?;
            let mut output = fs::OpenOptions::new().write(true).create_new(true).open(&temp)?;
            std::io::copy(&mut input, &mut output)?;
            output.sync_all()?;
            drop(output);
            if hash_file(&temp)? != digest { return Err("Artifact changed while being stored".into()); }
            match fs::rename(&temp, &destination) {
                Ok(()) => {},
                Err(_error) if destination.exists() => {
                    if !self.verify(&digest)? { return Err("Concurrent artifact publication produced a corrupt object".into()); }
                    let _ = fs::remove_file(&temp);
                }
                Err(error) => return Err(Box::new(error)),
            }
            Ok(())
        })();
        if result.is_err() { let _ = fs::remove_file(&temp); }
        result?;
        if hash_file(&destination)? != digest { return Err("Published artifact failed post-publication verification".into()); }
        Ok(StoredArtifact { sha256: digest, size_bytes: size, object_path: destination })
    }

    pub fn verify(&self, sha256: &str) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let path = self.object_path(sha256)?;
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => Ok(false),
            Ok(_) => Ok(hash_file(&path)? == sha256),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(Box::new(error)),
        }
    }

    /// Restore a verified object to a destination using a staged copy. The
    /// destination is not replaced until the copied bytes pass SHA-256 checks.
    pub fn restore(&self, sha256: &str, destination: &Path) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let source = self.object_path(sha256)?;
        if !self.verify(sha256)? { return Err("Requested artifact is missing or failed SHA-256 verification".into()); }
        let parent = destination.parent().ok_or("Restore destination has no parent")?;
        fs::create_dir_all(parent)?;
        reject_symlink_components(parent)?;
        if let Ok(meta) = fs::symlink_metadata(destination) {
            if meta.file_type().is_symlink() || !meta.is_file() { return Err("Restore destination must be a regular file".into()); }
        }
        let temp = parent.join(format!(".artifact-{}.tmp", uuid::Uuid::new_v4().simple()));
        let result = (|| -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            fs::copy(&source, &temp)?;
            if hash_file(&temp)? != sha256 { return Err("Restored artifact failed SHA-256 verification".into()); }
            if destination.exists() { fs::remove_file(destination)?; }
            fs::rename(&temp, destination)?;
            Ok(())
        })();
        if result.is_err() { let _ = fs::remove_file(&temp); }
        result
    }

    fn object_path(&self, sha256: &str) -> Result<PathBuf, Box<dyn std::error::Error + Send + Sync>> {
        if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("Invalid SHA-256 artifact identifier".into());
        }
        let digest = sha256.to_ascii_lowercase();
        Ok(self.root.join("sha256").join(&digest[..2]).join(digest))
    }
}

fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop { let count = file.read(&mut buffer)?; if count == 0 { break; } hasher.update(&buffer[..count]); }
    Ok(format!("{:x}", hasher.finalize()))
}

fn hash_and_size(path: &Path) -> std::io::Result<(String, u64)> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop { let count = file.read(&mut buffer)?; if count == 0 { break; } size += count as u64; hasher.update(&buffer[..count]); }
    Ok((format!("{:x}", hasher.finalize()), size))
}

fn reject_symlink_components(path: &Path) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let absolute = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir()?.join(path) };
    let mut current = PathBuf::new();
    for component in absolute.components() {
        current.push(component.as_os_str());
        if let Ok(metadata) = fs::symlink_metadata(&current) {
            if metadata.file_type().is_symlink() { return Err(format!("Restore destination traverses a symlink: {}", current.display()).into()); }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stores_verifies_and_restores_content_addressed_artifact() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source.bin");
        fs::write(&source, b"csquared artifact v1").unwrap();
        let store = ArtifactStore::open(temp.path().join("store")).unwrap();
        let first = store.store_file(&source).unwrap();
        let second = store.store_file(&source).unwrap();
        assert_eq!(first, second);
        assert!(store.verify(&first.sha256).unwrap());
        let restored = temp.path().join("restored").join("output.bin");
        store.restore(&first.sha256, &restored).unwrap();
        assert_eq!(fs::read(restored).unwrap(), b"csquared artifact v1");
    }

    #[test]
    fn rejects_invalid_digests_and_detects_corrupt_objects() {
        let temp = tempfile::tempdir().unwrap();
        let store = ArtifactStore::open(temp.path().join("store")).unwrap();
        assert!(store.verify("not-a-digest").is_err());
        let source = temp.path().join("source.bin");
        fs::write(&source, b"original").unwrap();
        let stored = store.store_file(&source).unwrap();
        fs::write(&stored.object_path, b"tampered").unwrap();
        assert!(!store.verify(&stored.sha256).unwrap());
        assert!(store.restore(&stored.sha256, &temp.path().join("out")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_sources() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("real"); fs::write(&source, b"x").unwrap();
        let link = temp.path().join("link"); symlink(&source, &link).unwrap();
        let store = ArtifactStore::open(temp.path().join("store")).unwrap();
        assert!(store.store_file(&link).is_err());
    }
}
