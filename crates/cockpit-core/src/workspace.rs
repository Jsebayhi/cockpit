//! Registered workspace folders.

use serde::{Deserialize, Serialize};

use crate::{BrowsingContextId, DomainError, WorkspaceId};

#[derive(Deserialize)]
struct RawWorkspace {
    id: WorkspaceId,
    name: String,
    root_path: String,
    #[serde(default)]
    extra_roots: Vec<String>,
    #[serde(default)]
    default_browsing_context_id: Option<BrowsingContextId>,
}

/// Registered workspace containing one or more root folders and agent sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawWorkspace")]
pub struct Workspace {
    id: WorkspaceId,
    name: String,
    root_path: String,
    #[serde(default)]
    extra_roots: Vec<String>,
    #[serde(default)]
    default_browsing_context_id: Option<BrowsingContextId>,
}

impl TryFrom<RawWorkspace> for Workspace {
    type Error = DomainError;

    fn try_from(raw: RawWorkspace) -> Result<Self, Self::Error> {
        let mut ws = Self::with_id(raw.id, raw.name, raw.root_path)?;
        for extra in raw.extra_roots {
            ws.add_root(extra)?;
        }
        ws.default_browsing_context_id = raw.default_browsing_context_id;
        Ok(ws)
    }
}

fn normalize_workspace_path(raw: &str) -> Result<String, DomainError> {
    let trimmed = raw.trim().trim_end_matches('/');
    let normalized = if trimmed.is_empty() && raw.trim().starts_with('/') {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    };
    if normalized.is_empty() || !normalized.starts_with('/') {
        return Err(DomainError::InvalidWorkspacePath(raw.to_owned()));
    }
    Ok(normalized)
}

impl Workspace {
    pub fn new(name: impl Into<String>, root_path: impl Into<String>) -> Result<Self, DomainError> {
        Self::with_id(WorkspaceId::new(), name, root_path)
    }

    pub fn with_id(
        id: WorkspaceId,
        name: impl Into<String>,
        root_path: impl Into<String>,
    ) -> Result<Self, DomainError> {
        let name = name.into();
        let trimmed_name = name.trim();
        if trimmed_name.is_empty() {
            return Err(DomainError::EmptyWorkspaceName);
        }
        let root_path = normalize_workspace_path(&root_path.into())?;
        Ok(Self {
            id,
            name: trimmed_name.to_owned(),
            root_path,
            extra_roots: Vec::new(),
            default_browsing_context_id: None,
        })
    }

    #[must_use]
    pub const fn default_browsing_context_id(&self) -> Option<&BrowsingContextId> {
        self.default_browsing_context_id.as_ref()
    }

    pub fn set_default_browsing_context_id(&mut self, id: Option<BrowsingContextId>) {
        self.default_browsing_context_id = id;
    }

    #[must_use]
    pub const fn id(&self) -> WorkspaceId {
        self.id
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub fn root_path(&self) -> &str {
        &self.root_path
    }

    #[must_use]
    pub fn extra_roots(&self) -> &[String] {
        &self.extra_roots
    }

    /// Returns all root folder paths in order (primary root first).
    #[must_use]
    pub fn roots(&self) -> Vec<&str> {
        let mut out = Vec::with_capacity(self.extra_roots.len().saturating_add(1));
        out.push(self.root_path.as_str());
        for extra in &self.extra_roots {
            out.push(extra.as_str());
        }
        out
    }

    /// Adds an additional absolute root folder path (deduplicated).
    pub fn add_root(&mut self, path: impl Into<String>) -> Result<(), DomainError> {
        let normalized = normalize_workspace_path(&path.into())?;
        if self.root_path == normalized || self.extra_roots.iter().any(|r| r == &normalized) {
            return Ok(());
        }
        self.extra_roots.push(normalized);
        Ok(())
    }

    /// Removes a root folder path. Fails if it is not present or is the last remaining root.
    pub fn remove_root(&mut self, path: &str) -> Result<(), DomainError> {
        if let Some(pos) = self.extra_roots.iter().position(|r| r == path) {
            self.extra_roots.remove(pos);
            return Ok(());
        }
        if self.root_path == path && !self.extra_roots.is_empty() {
            self.root_path = self.extra_roots.remove(0);
            return Ok(());
        }
        Err(DomainError::InvalidWorkspacePath(path.to_owned()))
    }
}
