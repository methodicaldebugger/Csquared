//! Durable coordinator-side job journal.
//!
//! The journal records an idempotency key and the worker selected for it before
//! the network submission. Repeating a submission after a coordinator restart
//! therefore targets the same worker, whose worker-side Idempotency-Key support
//! returns the original job instead of launching a duplicate build.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};
use tokio::sync::Mutex;
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordinatorJobRecord {
    pub schema_version: u32,
    pub idempotency_key: String,
    pub worker_id: String,
    pub job_id: Option<String>,
    pub updated_unix_seconds: u64,
}

#[derive(Clone)]
pub struct CoordinatorJournal {
    path: PathBuf,
    records: Arc<Mutex<BTreeMap<String, CoordinatorJobRecord>>>,
}

impl CoordinatorJournal {
    pub async fn open(path: impl Into<PathBuf>) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let path = path.into();
        if let Some(parent) = path.parent() { tokio::fs::create_dir_all(parent).await?; }
        let records = match tokio::fs::read(&path).await {
            Ok(bytes) => {
                let records: BTreeMap<String, CoordinatorJobRecord> = serde_json::from_slice(&bytes)?;
                for (key, record) in &records {
                    if key != &record.idempotency_key || key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) || record.schema_version != 1 {
                        return Err("Coordinator journal contains an invalid record".into());
                    }
                }
                records
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(error.into()),
        };
        Ok(Self { path, records: Arc::new(Mutex::new(records)) })
    }

    pub async fn get(&self, key: &str) -> Option<CoordinatorJobRecord> {
        self.records.lock().await.get(key).cloned()
    }

    /// Reserve a key under the journal mutex. Existing reservations win,
    /// making concurrent submissions converge on one worker.
    pub async fn reserve(&self, key: &str, worker_id: &str) -> Result<CoordinatorJobRecord, Box<dyn std::error::Error + Send + Sync>> {
        if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) || worker_id.trim().is_empty() {
            return Err("Invalid coordinator reservation".into());
        }
        let mut records = self.records.lock().await;
        if let Some(existing) = records.get(key) { return Ok(existing.clone()); }
        let record = CoordinatorJobRecord { schema_version: 1, idempotency_key: key.to_string(), worker_id: worker_id.to_string(),
            job_id: None, updated_unix_seconds: now() };
        records.insert(key.to_string(), record.clone());
        self.persist_locked(&records).await?;
        Ok(record)
    }

    pub async fn set_job_id(&self, key: &str, job_id: &str) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let mut records = self.records.lock().await;
        let record = records.get_mut(key).ok_or("Coordinator reservation does not exist")?;
        record.job_id = Some(job_id.to_string());
        record.updated_unix_seconds = now();
        self.persist_locked(&records).await
    }

    pub async fn all(&self) -> Vec<CoordinatorJobRecord> {
        self.records.lock().await.values().cloned().collect()
    }

    async fn persist_locked(&self, records: &BTreeMap<String, CoordinatorJobRecord>) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if let Some(parent) = self.path.parent() { tokio::fs::create_dir_all(parent).await?; }
        let bytes = serde_json::to_vec_pretty(records)?;
        let temp = self.path.with_extension(format!("{}.tmp", Uuid::new_v4()));
        tokio::fs::write(&temp, bytes).await?;
        // Windows does not replace an existing destination with rename().
        if self.path.exists() { tokio::fs::remove_file(&self.path).await?; }
        tokio::fs::rename(&temp, &self.path).await?;
        Ok(())
    }
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn journal_reservations_survive_restart_and_converge() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("coordinator.json");
        let key = "a".repeat(64);
        let journal = CoordinatorJournal::open(&path).await.unwrap();
        let first = journal.reserve(&key, "worker-a").await.unwrap();
        let second = journal.reserve(&key, "worker-b").await.unwrap();
        assert_eq!(first.worker_id, second.worker_id);
        journal.set_job_id(&key, "job-123").await.unwrap();
        drop(journal);
        let restored = CoordinatorJournal::open(&path).await.unwrap();
        let record = restored.get(&key).await.unwrap();
        assert_eq!(record.worker_id, "worker-a");
        assert_eq!(record.job_id.as_deref(), Some("job-123"));
    }
}
