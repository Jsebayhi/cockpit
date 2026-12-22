//! Navigation contexts and open tab state.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::{BrowsingContextId, DomainError, NavigationContextId, TabId, WebTabUrl, WorkspaceId};

/// Unified tab kinds hosted inside a session-bound Navigation Context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TabKind {
    File {
        path: String,
    },
    Diff {
        path: String,
    },
    Markdown {
        path: String,
    },
    Web {
        url: WebTabUrl,
        browsing_context_id: BrowsingContextId,
    },
    Canvas {
        sketch_path: String,
    },
}

/// A single tab inside a Navigation Context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tab {
    pub id: TabId,
    pub title: String,
    pub payload: TabKind,
}

fn default_context_name() -> String {
    "Default".to_owned()
}

#[derive(Deserialize)]
struct RawNavigationContext {
    id: NavigationContextId,
    #[serde(default = "default_context_name")]
    name: String,
    workspace_id: WorkspaceId,
    tabs: Vec<Tab>,
    active_tab: Option<TabId>,
    #[serde(default)]
    expanded_dirs: Vec<String>,
}

/// Persisted named UI layout state (open tabs, active tab, expanded tree) that can be
/// linked to zero, one, or many sessions and restored after sessions exit.
///
/// Invariants enforced on mutation and deserialization:
/// - All open `TabId`s are unique.
/// - `active_tab`, when `Some(id)`, always references an existing entry in `tabs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawNavigationContext")]
pub struct NavigationContext {
    id: NavigationContextId,
    #[serde(default = "default_context_name")]
    name: String,
    workspace_id: WorkspaceId,
    tabs: Vec<Tab>,
    active_tab: Option<TabId>,
    #[serde(default)]
    expanded_dirs: Vec<String>,
}

impl TryFrom<RawNavigationContext> for NavigationContext {
    type Error = DomainError;

    fn try_from(raw: RawNavigationContext) -> Result<Self, Self::Error> {
        let trimmed_name = raw.name.trim();
        let name = if trimmed_name.is_empty() {
            default_context_name()
        } else {
            trimmed_name.to_owned()
        };
        let mut seen = HashSet::with_capacity(raw.tabs.len());
        for tab in &raw.tabs {
            if !seen.insert(tab.id) {
                return Err(DomainError::DuplicateTabId { tab: tab.id });
            }
        }
        if let Some(active) = raw.active_tab {
            if !seen.contains(&active) {
                return Err(DomainError::DanglingActiveTab { tab: active });
            }
        }
        Ok(Self {
            id: raw.id,
            name,
            workspace_id: raw.workspace_id,
            tabs: raw.tabs,
            active_tab: raw.active_tab,
            expanded_dirs: raw.expanded_dirs,
        })
    }
}

impl NavigationContext {
    #[must_use]
    pub fn new(workspace_id: WorkspaceId) -> Self {
        Self {
            id: NavigationContextId::new(),
            name: default_context_name(),
            workspace_id,
            tabs: Vec::new(),
            active_tab: None,
            expanded_dirs: Vec::new(),
        }
    }

    pub fn named(name: impl Into<String>, workspace_id: WorkspaceId) -> Result<Self, DomainError> {
        let name = name.into();
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(DomainError::EmptyNavigationContextName);
        }
        Ok(Self {
            id: NavigationContextId::new(),
            name: trimmed.to_owned(),
            workspace_id,
            tabs: Vec::new(),
            active_tab: None,
            expanded_dirs: Vec::new(),
        })
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn rename(&mut self, new_name: impl Into<String>) -> Result<(), DomainError> {
        let new_name = new_name.into();
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err(DomainError::EmptyNavigationContextName);
        }
        self.name = trimmed.to_owned();
        Ok(())
    }

    #[must_use]
    pub fn expanded_dirs(&self) -> &[String] {
        &self.expanded_dirs
    }

    pub fn set_expanded_dirs(&mut self, dirs: Vec<String>) {
        self.expanded_dirs = dirs;
    }

    #[must_use]
    pub const fn id(&self) -> NavigationContextId {
        self.id
    }

    #[must_use]
    pub const fn workspace_id(&self) -> WorkspaceId {
        self.workspace_id
    }

    #[must_use]
    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    #[must_use]
    pub const fn active_tab(&self) -> Option<TabId> {
        self.active_tab
    }

    /// Opens a tab and focuses it immediately. Rejects duplicate `TabId`s.
    pub fn open_tab(&mut self, tab: Tab) -> Result<(), DomainError> {
        if self.tabs.iter().any(|existing| existing.id == tab.id) {
            return Err(DomainError::DuplicateTabId { tab: tab.id });
        }
        let id = tab.id;
        self.tabs.push(tab);
        self.active_tab = Some(id);
        Ok(())
    }

    /// Focuses an existing tab by ID.
    pub fn focus_tab(&mut self, tab_id: TabId) -> Result<(), DomainError> {
        if self.tabs.iter().any(|t| t.id == tab_id) {
            self.active_tab = Some(tab_id);
            Ok(())
        } else {
            Err(DomainError::TabNotFound { tab: tab_id })
        }
    }

    /// Closes a tab and safely updates the active tab focus.
    pub fn close_tab(&mut self, tab_id: TabId) -> Result<(), DomainError> {
        let Some(pos) = self.tabs.iter().position(|t| t.id == tab_id) else {
            return Err(DomainError::TabNotFound { tab: tab_id });
        };
        self.tabs.remove(pos);
        if self.active_tab == Some(tab_id) {
            self.active_tab = self.tabs.last().map(|t| t.id);
        }
        Ok(())
    }
}
