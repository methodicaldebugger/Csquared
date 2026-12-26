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
    /// Prepare a graph output path without following pre-existing symlink
    /// components. This is a defense-in-depth check; workers should still run
    /// untrusted builds in a VM/container boundary.
    pub fn prepare_output_path(root: &std::path::Path, relative: &str) -> Result<std::path::PathBuf, String> {
        let rel = std::path::Path::new(relative);
        if relative.is_empty() || rel.is_absolute() || rel.components().any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::CurDir | std::path::Component::RootDir | std::path::Component::Prefix(_))) {
            return Err(format!("Unsafe graph output path: {relative}"));
        }
        let canonical_root = std::fs::canonicalize(root).map_err(|e| e.to_string())?;
        let mut current = canonical_root.clone();
        let components: Vec<_> = rel.components().collect();
        for (index, component) in components.iter().enumerate() {
            current.push(component.as_os_str());
            if index + 1 == components.len() { break; }
            match std::fs::symlink_metadata(&current) {
                Ok(metadata) if metadata.file_type().is_symlink() => return Err(format!("Graph output traverses a symlink: {relative}")),
                Ok(metadata) if !metadata.is_dir() => return Err(format!("Graph output parent is not a directory: {relative}")),
                Ok(_) => {},
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => std::fs::create_dir(&current).map_err(|e| e.to_string())?,
                Err(error) => return Err(error.to_string()),
            }
        }
        if let Ok(metadata) = std::fs::symlink_metadata(&current) {
            if metadata.file_type().is_symlink() || !metadata.is_file() { return Err(format!("Graph output is a symlink or not a regular file: {relative}")); }
        }
        let parent = current.parent().ok_or("Graph output has no parent")?;
        let canonical_parent = std::fs::canonicalize(parent).map_err(|e| e.to_string())?;
        if !canonical_parent.starts_with(&canonical_root) { return Err(format!("Graph output escapes the workspace: {relative}")); }
        Ok(current)
    }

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

    /// Return deterministic scheduling waves. Nodes in a wave have no
    /// dependencies on one another and may execute concurrently.
    pub fn execution_levels(&self) -> Result<Vec<Vec<String>>, String> {
        self.validate()?;
        let mut indegree: BTreeMap<String, usize> = self.nodes.iter().map(|n| (n.id.clone(), n.depends_on.len())).collect();
        let mut ready: BTreeSet<String> = indegree.iter().filter_map(|(id, d)| if *d == 0 { Some(id.clone()) } else { None }).collect();
        let mut levels = Vec::new();
        let mut visited = 0usize;
        while !ready.is_empty() {
            let level: Vec<String> = ready.iter().cloned().collect();
            ready.clear();
            visited += level.len();
            for id in &level {
                for node in &self.nodes {
                    if node.depends_on.iter().any(|d| d == id) {
                        if let Some(degree) = indegree.get_mut(&node.id) {
                            *degree -= 1;
                            if *degree == 0 { ready.insert(node.id.clone()); }
                        }
                    }
                }
            }
            levels.push(level);
        }
        if visited != self.nodes.len() { return Err("Build graph contains a dependency cycle".into()); }
        Ok(levels)
    }

    pub fn execution_order(&self) -> Result<Vec<String>, String> {
        Ok(self.execution_levels()?.into_iter().flatten().collect())
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != 1 { return Err("Unsupported build graph schema version".into()); }
        if self.graph_id.trim().is_empty() { return Err("Build graph id cannot be empty".into()); }
        if self.nodes.is_empty() { return Err("Build graph must contain at least one node".into()); }
        let mut ids = BTreeSet::new();
        let mut output_paths = BTreeSet::new();
        for node in &self.nodes {
            if node.id.trim().is_empty() || !ids.insert(node.id.clone()) { return Err(format!("Empty or duplicate build node id: {}", node.id)); }
            if node.optimization > 3 { return Err(format!("Invalid optimization level on node {}", node.id)); }
            if node.language.trim().is_empty() || node.target.trim().is_empty() { return Err(format!("Node {} must declare language and target", node.id)); }
            for output in &node.outputs {
                if output.name.trim().is_empty() { return Err(format!("Node {} has an output with an empty name", node.id)); }
                if !output_paths.insert(output.path.clone()) { return Err(format!("Build graph declares output path more than once: {}", output.path)); }
            }
            for path in node.inputs.iter().chain(node.outputs.iter().map(|o| &o.path)) {
                let p = std::path::Path::new(path);
                if path.trim().is_empty() || p.is_absolute() || path.contains('\\') || path.contains(':') || p.components().any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::CurDir)) {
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
    fn returns_deterministic_topological_order() {
        let graph = BuildGraph { schema_version: 1, graph_id: "ok".into(), nodes: vec![
            BuildNode { id: "b".into(), language: "c".into(), target: "x".into(), optimization: 0, depends_on: vec!["a".into()], inputs: vec![], outputs: vec![], dependencies: BTreeMap::new(), environment: BTreeMap::new() },
            BuildNode { id: "a".into(), language: "c".into(), target: "x".into(), optimization: 0, depends_on: vec![], inputs: vec![], outputs: vec![], dependencies: BTreeMap::new(), environment: BTreeMap::new() },
        ]};
        assert_eq!(graph.execution_order().unwrap(), vec!["a", "b"]);
    }
    #[test]
    fn independent_nodes_share_a_scheduling_wave() {
        let graph = BuildGraph { schema_version: 1, graph_id: "waves".into(), nodes: vec![
            BuildNode { id: "a".into(), language: "c".into(), target: "x".into(), optimization: 0, depends_on: vec![], inputs: vec![], outputs: vec![], dependencies: BTreeMap::new(), environment: BTreeMap::new() },
            BuildNode { id: "b".into(), language: "c".into(), target: "x".into(), optimization: 0, depends_on: vec![], inputs: vec![], outputs: vec![], dependencies: BTreeMap::new(), environment: BTreeMap::new() },
            BuildNode { id: "c".into(), language: "c".into(), target: "x".into(), optimization: 0, depends_on: vec!["a".into(), "b".into()], inputs: vec![], outputs: vec![], dependencies: BTreeMap::new(), environment: BTreeMap::new() },
        ]};
        assert_eq!(graph.execution_levels().unwrap(), vec![vec!["a".to_string(), "b".to_string()], vec!["c".to_string()]]);
    }

    #[test]
    fn rejects_dependency_cycles() {
        let graph = BuildGraph { schema_version: 1, graph_id: "cycle".into(), nodes: vec![
            BuildNode { id: "a".into(), language: "c".into(), target: "x".into(), optimization: 0, depends_on: vec!["b".into()], inputs: vec![], outputs: vec![], dependencies: BTreeMap::new(), environment: BTreeMap::new() },
            BuildNode { id: "b".into(), language: "c".into(), target: "x".into(), optimization: 0, depends_on: vec!["a".into()], inputs: vec![], outputs: vec![], dependencies: BTreeMap::new(), environment: BTreeMap::new() },
        ]};
        assert!(graph.validate().is_err());
    }
}
