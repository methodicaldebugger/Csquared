//! Durable per-node execution journal for distributed DAG builds.
//!
//! This journal is separate from the submission journal to preserve the v0.6/v0.7
//! coordinator file format. It records observable node state and the worker/job
//! responsible for each attempt. A "succeeded" record is only written after the
//! caller has verified and materialized the node's artifacts.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};
use tokio::sync::Mutex;
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NodeExecutionState {
    Pending,
    Running,
    Succeeded,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NodeExecutionRecord {
    pub schema_version: u32,
    pub graph_id: String,
    pub node_id: String,
    pub state: NodeExecutionState,
    pub attempts: u32,
    pub worker_id: Option<String>,
    pub job_id: Option<String>,
    pub artifact_sha256: Vec<String>,
    pub last_error: Option<String>,
    pub updated_unix_seconds: u64,
}

#[derive(Clone)]
pub struct NodeExecutionJournal {
    path: PathBuf,
    records: Arc<Mutex<BTreeMap<String, NodeExecutionRecord>>>,
}

impl NodeExecutionJournal {
    pub async fn open(path: impl Into<PathBuf>) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let path = path.into();
        if let Some(parent) = path.parent() { tokio::fs::create_dir_all(parent).await?; }
        let records = match tokio::fs::read(&path).await {
            Ok(bytes) => {
                let records: BTreeMap<String, NodeExecutionRecord> = serde_json::from_slice(&bytes)?;
                for (key, record) in &records {
                    if record.schema_version != 1 || key != &record_key(&record.graph_id, &record.node_id)
                        || record.graph_id.trim().is_empty() || record.node_id.trim().is_empty() {
                        return Err("Node execution journal contains an invalid record".into());
                    }
                }
                records
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(error.into()),
        };
        Ok(Self { path, records: Arc::new(Mutex::new(records)) })
    }

    pub async fn get(&self, graph_id: &str, node_id: &str) -> Option<NodeExecutionRecord> {
        self.records.lock().await.get(&record_key(graph_id, node_id)).cloned()
    }

    pub async fn all(&self) -> Vec<NodeExecutionRecord> {
        self.records.lock().await.values().cloned().collect()
    }

    pub async fn record_started(&self, graph_id: &str, node_id: &str, worker_id: &str, job_id: &str)
        -> Result<NodeExecutionRecord, Box<dyn std::error::Error + Send + Sync>> {
        if graph_id.trim().is_empty() || node_id.trim().is_empty() || worker_id.trim().is_empty() || job_id.trim().is_empty() {
            return Err("Node execution journal requires graph, node, worker and job identifiers".into());
        }
        let key = record_key(graph_id, node_id);
        let mut records = self.records.lock().await;
        let attempts = records.get(&key).map(|r| r.attempts).unwrap_or(0).saturating_add(1);
        let record = NodeExecutionRecord {
            schema_version: 1, graph_id: graph_id.to_string(), node_id: node_id.to_string(),
            state: NodeExecutionState::Running, attempts, worker_id: Some(worker_id.to_string()),
            job_id: Some(job_id.to_string()), artifact_sha256: Vec::new(), last_error: None,
            updated_unix_seconds: now(),
        };
        records.insert(key, record.clone());
        self.persist_locked(&records).await?;
        Ok(record)
    }

    pub async fn record_succeeded(&self, graph_id: &str, node_id: &str, hashes: Vec<String>)
        -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let key = record_key(graph_id, node_id);
        let mut records = self.records.lock().await;
        let record = records.get_mut(&key).ok_or("Node execution was not recorded as running")?;
        if record.state != NodeExecutionState::Running { return Err("Only a running node can transition to succeeded".into()); }
        if hashes.iter().any(|hash| hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit())) {
            return Err("Node execution journal received an invalid artifact digest".into());
        }
        record.state = NodeExecutionState::Succeeded;
        record.artifact_sha256 = hashes;
        record.last_error = None;
        record.updated_unix_seconds = now();
        self.persist_locked(&records).await
    }

    pub async fn record_failed(&self, graph_id: &str, node_id: &str, error: impl Into<String>)
        -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let key = record_key(graph_id, node_id);
        let mut records = self.records.lock().await;
        let message = error.into();
        let record = records.entry(key).or_insert_with(|| NodeExecutionRecord {
            schema_version: 1, graph_id: graph_id.to_string(), node_id: node_id.to_string(),
            state: NodeExecutionState::Pending, attempts: 0, worker_id: None, job_id: None,
            artifact_sha256: Vec::new(), last_error: None, updated_unix_seconds: now(),
        });
        record.state = NodeExecutionState::Failed;
        record.last_error = Some(message);
        record.updated_unix_seconds = now();
        self.persist_locked(&records).await
    }

    /// Convert records left in `running` by a coordinator crash into explicit
    /// failed/interrupted records. The next invocation can safely create a new
    /// attempt; this journal does not claim that a remote worker stopped.
    pub async fn mark_interrupted(&self) -> Result<usize, Box<dyn std::error::Error + Send + Sync>> {
        let mut records = self.records.lock().await;
        let mut changed = 0;
        for record in records.values_mut() {
            if record.state == NodeExecutionState::Running {
                record.state = NodeExecutionState::Failed;
                record.last_error = Some("Coordinator restarted while this node was running; remote execution status must be reconciled before retry.".into());
                record.updated_unix_seconds = now();
                changed += 1;
            }
        }
        if changed > 0 { self.persist_locked(&records).await?; }
        Ok(changed)
    }

    async fn persist_locked(&self, records: &BTreeMap<String, NodeExecutionRecord>)
        -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if let Some(parent) = self.path.parent() { tokio::fs::create_dir_all(parent).await?; }
        let bytes = serde_json::to_vec_pretty(records)?;
        let temp = self.path.with_extension(format!("{}.tmp", Uuid::new_v4()));
        tokio::fs::write(&temp, bytes).await?;
        if self.path.exists() { tokio::fs::remove_file(&self.path).await?; }
        tokio::fs::rename(&temp, &self.path).await?;
        Ok(())
    }
}

fn record_key(graph_id: &str, node_id: &str) -> String {
    format!("{}:{}", crate::cache::hash_bytes(graph_id.as_bytes()), crate::cache::hash_bytes(node_id.as_bytes()))
}
fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn node_state_and_attempts_survive_restart() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("nodes.json");
        let journal = NodeExecutionJournal::open(&path).await.unwrap();
        journal.record_started("graph", "compile", "worker-a", "job-1").await.unwrap();
        journal.record_failed("graph", "compile", "worker disconnected").await.unwrap();
        journal.record_started("graph", "compile", "worker-b", "job-2").await.unwrap();
        journal.record_succeeded("graph", "compile", vec!["a".repeat(64)]).await.unwrap();
        drop(journal);
        let restored = NodeExecutionJournal::open(&path).await.unwrap();
        let record = restored.get("graph", "compile").await.unwrap();
        assert_eq!(record.state, NodeExecutionState::Succeeded);
        assert_eq!(record.attempts, 2);
        assert_eq!(record.worker_id.as_deref(), Some("worker-b"));
        assert_eq!(record.artifact_sha256, vec!["a".repeat(64)]);
    }

    #[tokio::test]
    async fn running_nodes_are_marked_interrupted_after_restart() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("nodes.json");
        let journal = NodeExecutionJournal::open(&path).await.unwrap();
        journal.record_started("graph", "link", "worker-a", "job-1").await.unwrap();
        drop(journal);
        let restored = NodeExecutionJournal::open(&path).await.unwrap();
        assert_eq!(restored.mark_interrupted().await.unwrap(), 1);
        let record = restored.get("graph", "link").await.unwrap();
        assert_eq!(record.state, NodeExecutionState::Failed);
        assert!(record.last_error.unwrap().contains("restarted"));
    }

    #[tokio::test]
    async fn only_running_nodes_can_be_marked_succeeded() {
        let temp = tempfile::tempdir().unwrap();
        let journal = NodeExecutionJournal::open(temp.path().join("nodes.json")).await.unwrap();
        assert!(journal.record_succeeded("g", "n", vec![]).await.is_err());
    }
}
