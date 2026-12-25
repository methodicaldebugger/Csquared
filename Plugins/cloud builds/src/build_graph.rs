//! Serializable build-graph and lockfile model. A graph declares the complete
//! set of source inputs, dependencies and outputs instead of relying on an
//! executor to guess project intent.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BuildGraph {
    pub schema_version: u32,
    pub graph_id: String,
    pub nodes: Vec<BuildNode>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BuildNode {
    pub id: String,
    pub language: String,
    pub target: String,
    #[serde(default)] pub optimization: u8,
    #[serde(default)] pub depends_on: Vec<String>,
    #[serde(default)] pub inputs: Vec<String>,
    #[serde(default)] pub outputs: Vec<OutputSpec>,
    #[serde(default)] pub dependencies: BTreeMap<String, String>,
    #[serde(default)] pub environment: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OutputSpec {
    pub name: String,
    /// Exact relative output path.
    pub path: String,
    #[serde(default)] pub required: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DependencyLock {
    pub schema_version: u32,
    pub graph_id: String,
    pub input_sha256: String,
    pub toolchains: BTreeMap<String, ToolchainProvenance>,
    pub dependencies: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolchainProvenance {
    pub executable: String,
    pub version: String,
    pub executable_sha256: Option<String>,
}

impl BuildGraph {
    /// Resolve all declared outputs for one node. Required missing outputs fail
    /// the build; optional missing outputs are omitted. Paths are confined to root.
    pub fn resolve_outputs(&self, node_id: &str, root: &std::path::Path) -> Result<Vec<std::path::PathBuf>, String> {
        self.validate()?;
        let node = self.nodes.iter().find(|node| node.id == node_id).ok_or_else(|| format!("Unknown build node: {node_id}"))?;
        let canonical_root = std::fs::canonicalize(root).map_err(|e| e.to_string())?;
        let mut resolved = Vec::new();
        for output in &node.outputs {
            let candidate = canonical_root.join(&output.path);
            if let Ok(metadata) = std::fs::symlink_metadata(&candidate) {
                if metadata.file_type().is_symlink() { return Err(format!("Declared output {} is a symlink", output.name)); }
            }
            let canonical = match std::fs::canonicalize(&candidate) {
                Ok(path) => path,
                Err(error) if !output.required && error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(format!("Declared output {} is unavailable: {error}", output.name)),
            };
            if !canonical.starts_with(&canonical_root) || !canonical.is_file() {
                return Err(format!("Declared output {} escapes the workspace or is not a file", output.name));
            }
            resolved.push(canonical);
        }
        Ok(resolved)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != 1 { return Err("Unsupported build graph schema version".into()); }
        if self.graph_id.trim().is_empty() { return Err("Build graph id cannot be empty".into()); }
        let mut ids = BTreeSet::new();
        for node in &self.nodes {
            if node.id.trim().is_empty() || !ids.insert(node.id.clone()) { return Err(format!("Empty or duplicate build node id: {}", node.id)); }
            if node.optimization > 3 { return Err(format!("Invalid optimization level on node {}", node.id)); }
            for path in node.inputs.iter().chain(node.outputs.iter().map(|o| &o.path)) {
                let p = std::path::Path::new(path);
                if p.is_absolute() || path.contains('\\') || path.contains(':') || p.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
                    return Err(format!("Build graph paths must be relative and cannot escape the workspace: {path}"));
                }
            }
        }
        for node in &self.nodes {
            let unique_dependencies: BTreeSet<&String> = node.depends_on.iter().collect();
            if unique_dependencies.len() != node.depends_on.len() { return Err(format!("Node {} declares a dependency more than once", node.id)); }
            for dependency in &node.depends_on {
                if !ids.contains(dependency) { return Err(format!("Node {} depends on unknown node {dependency}", node.id)); }
                if dependency == &node.id { return Err(format!("Node {} cannot depend on itself", node.id)); }
            }
        }
        // Kahn's algorithm also rejects cycles.
        let mut indegree: BTreeMap<&str, usize> = self.nodes.iter().map(|n| (n.id.as_str(), n.depends_on.len())).collect();
        let mut ready: Vec<&str> = indegree.iter().filter_map(|(id, d)| if *d == 0 { Some(*id) } else { None }).collect();
        let mut visited = 0;
        while let Some(id) = ready.pop() {
            visited += 1;
            for node in &self.nodes {
                if node.depends_on.iter().any(|d| d.as_str() == id) {
                    if let Some(d) = indegree.get_mut(node.id.as_str()) { *d -= 1; if *d == 0 { ready.push(node.id.as_str()); } }
                }
            }
        }
        if visited != self.nodes.len() { return Err("Build graph contains a dependency cycle".into()); }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_dependency_cycles() {
        let graph = BuildGraph { schema_version: 1, graph_id: "cycle".into(), nodes: vec![
            BuildNode { id: "a".into(), language: "c".into(), target: "x".into(), optimization: 0, depends_on: vec!["b".into()], inputs: vec![], outputs: vec![], dependencies: BTreeMap::new(), environment: BTreeMap::new() },
            BuildNode { id: "b".into(), language: "c".into(), target: "x".into(), optimization: 0, depends_on: vec!["a".into()], inputs: vec![], outputs: vec![], dependencies: BTreeMap::new(), environment: BTreeMap::new() },
        ]};
        assert!(graph.validate().is_err());
    }
}
