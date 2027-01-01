//! Root persisted `CockpitState` aggregate and pure domain transitions.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::{
    dedup_role_ids, default_notify_on, merge_effective_rules, AcpProfileConfig, AttentionState,
    BrowsingContext, BrowsingContextId, DomainError, NavigationContext, NavigationContextId,
    PermissionRole, ProfileId, RecoverableSession, RoleId, SessionId, SessionKind, SessionMetadata,
    SessionProfile, SessionRegistry, SuspendedSession, Tab, TabId, Workspace, WorkspaceId,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleUsageCounts {
    pub live_sessions: usize,
    pub suspended_sessions: usize,
    pub profiles: usize,
}

/// Current schema version for persisted `CockpitState`.
pub const STATE_SCHEMA_VERSION: u32 = 2;

#[derive(Deserialize)]
struct RawCockpitState {
    version: u32,
    workspaces: Vec<Workspace>,
    sessions: Vec<SessionMetadata>,
    registry: SessionRegistry,
    #[serde(default)]
    profiles: Vec<SessionProfile>,
    #[serde(default)]
    permission_roles: Vec<PermissionRole>,
    #[serde(default)]
    profiles_seeded: bool,
    #[serde(default)]
    navigation_contexts: Vec<NavigationContext>,
    #[serde(default)]
    browsing_contexts: Vec<BrowsingContext>,
    #[serde(default)]
    boot_id: Option<String>,
    #[serde(default)]
    recoverable_sessions: Vec<RecoverableSession>,
    #[serde(default)]
    suspended_sessions: Vec<SuspendedSession>,
}

/// Root persisted state surviving `cockpitd` hot-redeploys and restarts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawCockpitState")]
pub struct CockpitState {
    version: u32,
    workspaces: Vec<Workspace>,
    sessions: Vec<SessionMetadata>,
    registry: SessionRegistry,
    #[serde(default)]
    profiles: Vec<SessionProfile>,
    #[serde(default)]
    permission_roles: Vec<PermissionRole>,
    #[serde(default)]
    profiles_seeded: bool,
    #[serde(default)]
    navigation_contexts: Vec<NavigationContext>,
    #[serde(default)]
    browsing_contexts: Vec<BrowsingContext>,
    #[serde(default)]
    boot_id: Option<String>,
    #[serde(default)]
    recoverable_sessions: Vec<RecoverableSession>,
    #[serde(default)]
    suspended_sessions: Vec<SuspendedSession>,
}

impl Default for CockpitState {
    fn default() -> Self {
        Self::new()
    }
}

impl TryFrom<RawCockpitState> for CockpitState {
    type Error = DomainError;

    fn try_from(raw: RawCockpitState) -> Result<Self, Self::Error> {
        if raw.version != STATE_SCHEMA_VERSION {
            return Err(DomainError::UnsupportedSchemaVersion(raw.version));
        }
        let mut seen_bc = HashSet::with_capacity(raw.browsing_contexts.len());
        for bc in &raw.browsing_contexts {
            if !seen_bc.insert(bc.id.clone()) {
                return Err(DomainError::DuplicateBrowsingContextId {
                    context: bc.id.clone(),
                });
            }
        }
        let mut seen_roles = HashSet::with_capacity(raw.permission_roles.len());
        for role in &raw.permission_roles {
            if !seen_roles.insert(role.id) {
                return Err(DomainError::DuplicatePermissionRoleId { role: role.id });
            }
        }
        let mut seen_ws = HashSet::with_capacity(raw.workspaces.len());
        for ws in &raw.workspaces {
            if !seen_ws.insert(ws.id()) {
                return Err(DomainError::DuplicateWorkspaceId { workspace: ws.id() });
            }
            if let Some(bc_id) = ws.default_browsing_context_id() {
                if !seen_bc.contains(bc_id) {
                    return Err(DomainError::BrowsingContextNotFound {
                        context: bc_id.clone(),
                    });
                }
            }
        }
        let mut ctx_ws: HashMap<NavigationContextId, WorkspaceId> =
            HashMap::with_capacity(raw.navigation_contexts.len());
        let mut ws_with_ctx: HashSet<WorkspaceId> = HashSet::with_capacity(raw.workspaces.len());
        for ctx in &raw.navigation_contexts {
            if !seen_ws.contains(&ctx.workspace_id()) {
                return Err(DomainError::WorkspaceNotFound {
                    workspace: ctx.workspace_id(),
                });
            }
            if ctx_ws.insert(ctx.id(), ctx.workspace_id()).is_some() {
                return Err(DomainError::DuplicateNavigationContextId { context: ctx.id() });
            }
            ws_with_ctx.insert(ctx.workspace_id());
        }
        let mut seen_sessions = HashSet::with_capacity(raw.sessions.len());
        for session in &raw.sessions {
            if !seen_sessions.insert(session.id) {
                return Err(DomainError::DuplicateSessionId {
                    session: session.id,
                });
            }
            if !seen_ws.contains(&session.workspace_id) {
                return Err(DomainError::WorkspaceNotFound {
                    workspace: session.workspace_id,
                });
            }
            let Some(&nav_ws) = ctx_ws.get(&session.navigation_context_id) else {
                return Err(DomainError::NavigationContextNotFound {
                    context: session.navigation_context_id,
                });
            };
            if nav_ws != session.workspace_id {
                return Err(DomainError::CrossWorkspaceContextLink {
                    session: session.id,
                    context: session.navigation_context_id,
                });
            }
        }
        for susp in &raw.suspended_sessions {
            if !seen_sessions.insert(susp.session.id) {
                return Err(DomainError::DuplicateSessionId {
                    session: susp.session.id,
                });
            }
            if !seen_ws.contains(&susp.session.workspace_id) {
                return Err(DomainError::WorkspaceNotFound {
                    workspace: susp.session.workspace_id,
                });
            }
            let Some(&nav_ws) = ctx_ws.get(&susp.session.navigation_context_id) else {
                return Err(DomainError::NavigationContextNotFound {
                    context: susp.session.navigation_context_id,
                });
            };
            if nav_ws != susp.session.workspace_id {
                return Err(DomainError::CrossWorkspaceContextLink {
                    session: susp.session.id,
                    context: susp.session.navigation_context_id,
                });
            }
        }
        if let Some(active) = raw.registry.active_session() {
            if !raw.sessions.iter().any(|s| s.id == active) {
                return Err(DomainError::DanglingActiveSession { session: active });
            }
        }
        let mut navigation_contexts = raw.navigation_contexts;
        for ws in &raw.workspaces {
            if !ws_with_ctx.contains(&ws.id()) {
                navigation_contexts.push(NavigationContext::new(ws.id()));
            }
        }
        Ok(Self {
            version: raw.version,
            workspaces: raw.workspaces,
            sessions: raw.sessions,
            registry: raw.registry,
            profiles: raw.profiles,
            permission_roles: raw.permission_roles,
            profiles_seeded: raw.profiles_seeded,
            navigation_contexts,
            browsing_contexts: raw.browsing_contexts,
            boot_id: raw.boot_id,
            recoverable_sessions: raw.recoverable_sessions,
            suspended_sessions: raw.suspended_sessions,
        })
    }
}

impl CockpitState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            version: STATE_SCHEMA_VERSION,
            workspaces: Vec::new(),
            sessions: Vec::new(),
            registry: SessionRegistry::new(),
            profiles: Vec::new(),
            permission_roles: Vec::new(),
            profiles_seeded: false,
            navigation_contexts: Vec::new(),
            browsing_contexts: Vec::new(),
            boot_id: None,
            recoverable_sessions: Vec::new(),
            suspended_sessions: Vec::new(),
        }
    }

    #[must_use]
    pub fn browsing_contexts(&self) -> &[BrowsingContext] {
        &self.browsing_contexts
    }

    #[must_use]
    pub fn browsing_context(&self, id: &BrowsingContextId) -> Option<&BrowsingContext> {
        self.browsing_contexts.iter().find(|c| &c.id == id)
    }

    pub fn add_browsing_context(&mut self, ctx: BrowsingContext) -> Result<(), DomainError> {
        if self.browsing_contexts.iter().any(|c| c.id == ctx.id) {
            return Err(DomainError::DuplicateBrowsingContextId { context: ctx.id });
        }
        self.browsing_contexts.push(ctx);
        Ok(())
    }

    pub fn update_browsing_context(
        &mut self,
        id: &BrowsingContextId,
        name: impl Into<String>,
        color: Option<String>,
    ) -> Result<&BrowsingContext, DomainError> {
        let updated = BrowsingContext::new(id.clone(), name, color)?;
        let Some(existing) = self.browsing_contexts.iter_mut().find(|c| &c.id == id) else {
            return Err(DomainError::BrowsingContextNotFound {
                context: id.clone(),
            });
        };
        existing.name = updated.name;
        existing.color = updated.color;
        Ok(existing)
    }

    pub fn remove_browsing_context(&mut self, id: &BrowsingContextId) -> Result<(), DomainError> {
        let Some(pos) = self.browsing_contexts.iter().position(|c| &c.id == id) else {
            return Err(DomainError::BrowsingContextNotFound {
                context: id.clone(),
            });
        };
        if self.browsing_contexts.len() <= 1 {
            return Err(DomainError::CannotDeleteLastBrowsingContext);
        }
        self.browsing_contexts.remove(pos);
        for ws in &mut self.workspaces {
            if ws.default_browsing_context_id() == Some(id) {
                ws.set_default_browsing_context_id(None);
            }
        }
        Ok(())
    }

    /// Ensures a default `"personal"` Browsing Context exists when none are configured yet.
    pub fn seed_default_browsing_contexts_if_needed(&mut self) -> bool {
        if !self.browsing_contexts.is_empty() {
            return false;
        }
        if let Ok(id) = BrowsingContextId::new("personal") {
            if let Ok(ctx) = BrowsingContext::new(id, "Personal", Some("#388bfd".to_owned())) {
                self.browsing_contexts.push(ctx);
                return true;
            }
        }
        false
    }

    #[must_use]
    pub fn navigation_contexts(&self) -> &[NavigationContext] {
        &self.navigation_contexts
    }

    /// Creates a new named persistent `NavigationContext` in `workspace_id`.
    pub fn create_navigation_context(
        &mut self,
        name: impl Into<String>,
        workspace_id: WorkspaceId,
    ) -> Result<NavigationContextId, DomainError> {
        if self.find_workspace(workspace_id).is_none() {
            return Err(DomainError::WorkspaceNotFound {
                workspace: workspace_id,
            });
        }
        let ctx = NavigationContext::named(name, workspace_id)?;
        let id = ctx.id();
        self.navigation_contexts.push(ctx);
        Ok(id)
    }

    /// Clones an existing `NavigationContext`'s open tabs (with fresh `TabId`s) and expanded
    /// folders into a new named `NavigationContext` in `workspace_id`.
    pub fn clone_navigation_context(
        &mut self,
        source_id: NavigationContextId,
        new_name: impl Into<String>,
        workspace_id: WorkspaceId,
    ) -> Result<NavigationContextId, DomainError> {
        if self.find_workspace(workspace_id).is_none() {
            return Err(DomainError::WorkspaceNotFound {
                workspace: workspace_id,
            });
        }
        let Some(src) = self.navigation_context(source_id).cloned() else {
            return Err(DomainError::NavigationContextNotFound { context: source_id });
        };
        if src.workspace_id() != workspace_id {
            return Err(DomainError::WorkspaceNotFound {
                workspace: src.workspace_id(),
            });
        }
        let mut cloned = NavigationContext::named(new_name, workspace_id)?;
        cloned.set_expanded_dirs(src.expanded_dirs().to_vec());
        let mut active_cloned_tab = None;
        for t in src.tabs() {
            let new_tab_id = TabId::new();
            if src.active_tab() == Some(t.id) {
                active_cloned_tab = Some(new_tab_id);
            }
            let _ = cloned.open_tab(Tab {
                id: new_tab_id,
                title: t.title.clone(),
                payload: t.payload.clone(),
            });
        }
        if let Some(active_id) = active_cloned_tab {
            let _ = cloned.focus_tab(active_id);
        }
        let id = cloned.id();
        self.navigation_contexts.push(cloned);
        Ok(id)
    }

    #[must_use]
    pub fn navigation_context(&self, id: NavigationContextId) -> Option<&NavigationContext> {
        self.navigation_contexts.iter().find(|c| c.id() == id)
    }

    pub fn navigation_context_mut(
        &mut self,
        id: NavigationContextId,
    ) -> Result<&mut NavigationContext, DomainError> {
        self.navigation_contexts
            .iter_mut()
            .find(|c| c.id() == id)
            .ok_or(DomainError::NavigationContextNotFound { context: id })
    }

    pub fn rename_navigation_context(
        &mut self,
        id: NavigationContextId,
        new_name: impl Into<String>,
    ) -> Result<(), DomainError> {
        self.navigation_context_mut(id)?.rename(new_name)
    }

    /// Deletes a `NavigationContext` unless it has attached sessions or is the last context
    /// in its workspace.
    pub fn delete_navigation_context(
        &mut self,
        id: NavigationContextId,
    ) -> Result<(), DomainError> {
        let Some(pos) = self.navigation_contexts.iter().position(|c| c.id() == id) else {
            return Err(DomainError::NavigationContextNotFound { context: id });
        };
        let attached = self
            .sessions
            .iter()
            .filter(|s| s.navigation_context_id == id)
            .count()
            .saturating_add(
                self.suspended_sessions
                    .iter()
                    .filter(|s| s.session.navigation_context_id == id)
                    .count(),
            )
            .saturating_add(
                self.recoverable_sessions
                    .iter()
                    .filter(|r| r.navigation_context_id == id)
                    .count(),
            );
        if attached > 0 {
            return Err(DomainError::NavigationContextInUse {
                context: id,
                sessions: attached,
            });
        }
        let ws_id = self
            .navigation_contexts
            .get(pos)
            .ok_or(DomainError::NavigationContextNotFound { context: id })?
            .workspace_id();
        let ws_ctx_count = self
            .navigation_contexts
            .iter()
            .filter(|c| c.workspace_id() == ws_id)
            .count();
        if ws_ctx_count <= 1 {
            return Err(DomainError::CannotDeleteLastNavigationContext { workspace: ws_id });
        }
        self.navigation_contexts.remove(pos);
        Ok(())
    }

    /// Links (or re-links) an existing session to a `NavigationContext` in the same workspace.
    pub fn link_session_to_context(
        &mut self,
        session_id: SessionId,
        context_id: NavigationContextId,
    ) -> Result<(), DomainError> {
        let Some(session_ws) = self
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .map(|s| s.workspace_id)
        else {
            return Err(DomainError::SessionNotFound {
                session: session_id,
            });
        };
        let Some(ctx) = self.navigation_context(context_id) else {
            return Err(DomainError::NavigationContextNotFound {
                context: context_id,
            });
        };
        if ctx.workspace_id() != session_ws {
            return Err(DomainError::CrossWorkspaceContextLink {
                session: session_id,
                context: context_id,
            });
        }
        if let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) {
            meta.navigation_context_id = context_id;
        }
        Ok(())
    }

    #[must_use]
    pub fn session_context_id(&self, session_id: SessionId) -> Option<NavigationContextId> {
        self.sessions
            .iter()
            .find(|s| s.id == session_id)
            .map(|s| s.navigation_context_id)
    }

    #[must_use]
    pub fn session_context(&self, session_id: SessionId) -> Option<&NavigationContext> {
        self.session_context_id(session_id)
            .and_then(|cid| self.navigation_context(cid))
    }

    /// Seeds the editable predefined profiles (`Bash Shell`, `Antigravity (agy)`, `Gemini CLI`)
    /// exactly once on first boot. Returns `true` if state was modified.
    pub fn seed_default_profiles_if_needed(&mut self) -> bool {
        if self.profiles_seeded {
            return false;
        }
        self.profiles_seeded = true;
        if self.profiles.is_empty() {
            self.profiles.extend([
                SessionProfile {
                    id: ProfileId::new(),
                    name: "Bash Shell".to_owned(),
                    icon: "🐚".to_owned(),
                    kind: SessionKind::Tmux,
                    acp: None,
                    command: String::new(),
                    args: Vec::new(),
                    default_dir: None,
                    env: HashMap::new(),
                    mouse_mode: true,
                    supports_image_paste: false,
                    image_paste_mode: crate::ImagePasteMode::Disabled,
                    agent: crate::AgentBehavior::default(),
                    notify_on: default_notify_on(),
                    allowed_spawn_profiles: Vec::new(),
                    auto_approve_tools: Vec::new(),
                    permission_role_ids: Vec::new(),
                },
                SessionProfile {
                    id: ProfileId::new(),
                    name: "Antigravity (agy)".to_owned(),
                    icon: "🚀".to_owned(),
                    kind: SessionKind::Tmux,
                    acp: None,
                    command: "agy".to_owned(),
                    args: Vec::new(),
                    default_dir: None,
                    env: HashMap::from([(
                        "AGY_CLI_AUTO_COMPACT_OVERRIDE".to_owned(),
                        "100k".to_owned(),
                    )]),
                    mouse_mode: true,
                    supports_image_paste: true,
                    image_paste_mode: crate::ImagePasteMode::BracketedPath,
                    agent: crate::AgentBehavior::agy(),
                    notify_on: default_notify_on(),
                    allowed_spawn_profiles: Vec::new(),
                    auto_approve_tools: Vec::new(),
                    permission_role_ids: Vec::new(),
                },
                SessionProfile {
                    id: ProfileId::new(),
                    name: "Gemini CLI".to_owned(),
                    icon: "✨".to_owned(),
                    kind: SessionKind::Tmux,
                    acp: None,
                    command: "gemini".to_owned(),
                    args: Vec::new(),
                    default_dir: None,
                    env: HashMap::new(),
                    mouse_mode: true,
                    supports_image_paste: true,
                    image_paste_mode: crate::ImagePasteMode::AtPath,
                    agent: crate::AgentBehavior::gemini(),
                    notify_on: default_notify_on(),
                    allowed_spawn_profiles: Vec::new(),
                    auto_approve_tools: Vec::new(),
                    permission_role_ids: Vec::new(),
                },
                SessionProfile {
                    id: ProfileId::new(),
                    name: "Antigravity (ACP)".to_owned(),
                    icon: "✦".to_owned(),
                    kind: SessionKind::Acp,
                    acp: Some(AcpProfileConfig::agy()),
                    command: "agy".to_owned(),
                    args: Vec::new(),
                    default_dir: None,
                    env: HashMap::from([(
                        "AGY_CLI_AUTO_COMPACT_OVERRIDE".to_owned(),
                        "100k".to_owned(),
                    )]),
                    mouse_mode: true,
                    supports_image_paste: false,
                    image_paste_mode: crate::ImagePasteMode::Disabled,
                    agent: crate::AgentBehavior::default(),
                    notify_on: vec![
                        AttentionState::NeedsInput,
                        AttentionState::Idle,
                        AttentionState::Errored,
                    ],
                    allowed_spawn_profiles: Vec::new(),
                    auto_approve_tools: Vec::new(),
                    permission_role_ids: Vec::new(),
                },
                SessionProfile {
                    id: ProfileId::new(),
                    name: "Gemini CLI (ACP)".to_owned(),
                    icon: "✦".to_owned(),
                    kind: SessionKind::Acp,
                    acp: Some(AcpProfileConfig::gemini()),
                    command: "gemini".to_owned(),
                    args: Vec::new(),
                    default_dir: None,
                    env: HashMap::new(),
                    mouse_mode: true,
                    supports_image_paste: false,
                    image_paste_mode: crate::ImagePasteMode::Disabled,
                    agent: crate::AgentBehavior::default(),
                    notify_on: vec![
                        AttentionState::NeedsInput,
                        AttentionState::Idle,
                        AttentionState::Errored,
                    ],
                    allowed_spawn_profiles: Vec::new(),
                    auto_approve_tools: Vec::new(),
                    permission_role_ids: Vec::new(),
                },
            ]);
        }
        true
    }

    pub fn ensure_default_acp_profiles(&mut self) -> bool {
        if self.profiles.iter().any(|p| p.kind == SessionKind::Acp) {
            return false;
        }
        self.profiles.extend([
            SessionProfile {
                id: ProfileId::new(),
                name: "Antigravity (ACP)".to_owned(),
                icon: "✦".to_owned(),
                kind: SessionKind::Acp,
                acp: Some(AcpProfileConfig::agy()),
                command: "agy".to_owned(),
                args: Vec::new(),
                default_dir: None,
                env: HashMap::from([(
                    "AGY_CLI_AUTO_COMPACT_OVERRIDE".to_owned(),
                    "100k".to_owned(),
                )]),
                mouse_mode: true,
                supports_image_paste: false,
                image_paste_mode: crate::ImagePasteMode::Disabled,
                agent: crate::AgentBehavior::default(),
                notify_on: vec![
                    AttentionState::NeedsInput,
                    AttentionState::Idle,
                    AttentionState::Errored,
                ],
                allowed_spawn_profiles: Vec::new(),
                auto_approve_tools: Vec::new(),
                permission_role_ids: Vec::new(),
            },
            SessionProfile {
                id: ProfileId::new(),
                name: "Gemini CLI (ACP)".to_owned(),
                icon: "✦".to_owned(),
                kind: SessionKind::Acp,
                acp: Some(AcpProfileConfig::gemini()),
                command: "gemini".to_owned(),
                args: Vec::new(),
                default_dir: None,
                env: HashMap::new(),
                mouse_mode: true,
                supports_image_paste: false,
                image_paste_mode: crate::ImagePasteMode::Disabled,
                agent: crate::AgentBehavior::default(),
                notify_on: vec![
                    AttentionState::NeedsInput,
                    AttentionState::Idle,
                    AttentionState::Errored,
                ],
                allowed_spawn_profiles: Vec::new(),
                auto_approve_tools: Vec::new(),
                permission_role_ids: Vec::new(),
            },
        ]);
        true
    }

    #[must_use]
    pub fn profiles(&self) -> &[SessionProfile] {
        &self.profiles
    }

    #[must_use]
    pub fn permission_roles(&self) -> &[PermissionRole] {
        &self.permission_roles
    }

    #[must_use]
    pub fn permission_role(&self, id: RoleId) -> Option<&PermissionRole> {
        self.permission_roles.iter().find(|r| r.id == id)
    }

    pub fn create_permission_role(
        &mut self,
        mut role: PermissionRole,
    ) -> Result<RoleId, DomainError> {
        let trimmed = role.name.trim().to_owned();
        if trimmed.is_empty() {
            return Err(DomainError::EmptyPermissionRoleName);
        }
        if self.permission_roles.iter().any(|r| r.id == role.id) {
            return Err(DomainError::DuplicatePermissionRoleId { role: role.id });
        }
        role.name = trimmed;
        role.description = role.description.and_then(|d| {
            let t = d.trim().to_owned();
            if t.is_empty() {
                None
            } else {
                Some(t)
            }
        });
        role.rules = crate::normalize_auto_approve_tools(role.rules);
        let id = role.id;
        self.permission_roles.push(role);
        Ok(id)
    }

    pub fn update_permission_role(
        &mut self,
        mut role: PermissionRole,
    ) -> Result<Vec<SessionId>, DomainError> {
        let trimmed = role.name.trim().to_owned();
        if trimmed.is_empty() {
            return Err(DomainError::EmptyPermissionRoleName);
        }
        let Some(existing) = self.permission_roles.iter_mut().find(|r| r.id == role.id) else {
            return Err(DomainError::PermissionRoleNotFound { role: role.id });
        };
        role.name = trimmed;
        role.description = role.description.and_then(|d| {
            let t = d.trim().to_owned();
            if t.is_empty() {
                None
            } else {
                Some(t)
            }
        });
        role.rules = crate::normalize_auto_approve_tools(role.rules);
        let role_id = role.id;
        *existing = role;
        Ok(self.live_sessions_referencing_role(role_id))
    }

    pub fn delete_permission_role(&mut self, id: RoleId) -> Result<Vec<SessionId>, DomainError> {
        let Some(pos) = self.permission_roles.iter().position(|r| r.id == id) else {
            return Err(DomainError::PermissionRoleNotFound { role: id });
        };
        let affected = self.live_sessions_referencing_role(id);
        self.permission_roles.remove(pos);
        for profile in &mut self.profiles {
            profile.permission_role_ids.retain(|rid| *rid != id);
        }
        for session in &mut self.sessions {
            session.permission_role_ids.retain(|rid| *rid != id);
        }
        for suspended in &mut self.suspended_sessions {
            suspended
                .session
                .permission_role_ids
                .retain(|rid| *rid != id);
        }
        for recoverable in &mut self.recoverable_sessions {
            recoverable.permission_role_ids.retain(|rid| *rid != id);
        }
        Ok(affected)
    }

    pub fn add_role_auto_approve_tool(
        &mut self,
        role_id: RoleId,
        tool_kind: &str,
    ) -> Result<(Vec<String>, Vec<SessionId>), DomainError> {
        let Some(role) = self.permission_roles.iter_mut().find(|r| r.id == role_id) else {
            return Err(DomainError::PermissionRoleNotFound { role: role_id });
        };
        let normalized = crate::normalize_auto_approve_tools(vec![tool_kind.to_owned()]);
        for t in normalized {
            if let Some(key) = crate::shell_policy::shell_rule_prefix_key(&t) {
                role.rules.retain(|e| {
                    crate::shell_policy::shell_rule_prefix_key(e).as_deref() != Some(key.as_str())
                });
            }
            if !role.rules.contains(&t) {
                role.rules.push(t);
            }
        }
        let updated = role.rules.clone();
        let affected = self.live_sessions_referencing_role(role_id);
        Ok((updated, affected))
    }

    pub fn set_session_permission_role_ids(
        &mut self,
        session_id: SessionId,
        role_ids: Vec<RoleId>,
    ) -> Result<Vec<RoleId>, DomainError> {
        let deduped = dedup_role_ids(role_ids);
        for rid in &deduped {
            if !self.permission_roles.iter().any(|r| r.id == *rid) {
                return Err(DomainError::PermissionRoleNotFound { role: *rid });
            }
        }
        if let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) {
            meta.permission_role_ids.clone_from(&deduped);
            return Ok(deduped);
        }
        if let Some(suspended) = self
            .suspended_sessions
            .iter_mut()
            .find(|s| s.session.id == session_id)
        {
            suspended.session.permission_role_ids.clone_from(&deduped);
            return Ok(deduped);
        }
        Err(DomainError::SessionNotFound {
            session: session_id,
        })
    }

    #[must_use]
    pub fn effective_rules_for_role_ids(
        &self,
        role_ids: &[RoleId],
        direct_rules: &[String],
    ) -> Vec<String> {
        let mut lists: Vec<&[String]> = Vec::with_capacity(role_ids.len().saturating_add(1));
        for rid in role_ids {
            if let Some(role) = self.permission_role(*rid) {
                lists.push(&role.rules);
            }
        }
        lists.push(direct_rules);
        merge_effective_rules(&lists)
    }

    #[must_use]
    pub fn effective_profile_auto_approve_tools(&self, profile: &SessionProfile) -> Vec<String> {
        self.effective_rules_for_role_ids(&profile.permission_role_ids, &profile.auto_approve_tools)
    }

    #[must_use]
    pub fn effective_session_auto_approve_tools(
        &self,
        session_id: SessionId,
    ) -> Option<Vec<String>> {
        if let Some(meta) = self.sessions.iter().find(|s| s.id == session_id) {
            return Some(self.effective_rules_for_role_ids(
                &meta.permission_role_ids,
                &meta.auto_approve_tools,
            ));
        }
        if let Some(suspended) = self
            .suspended_sessions
            .iter()
            .find(|s| s.session.id == session_id)
        {
            return Some(self.effective_rules_for_role_ids(
                &suspended.session.permission_role_ids,
                &suspended.session.auto_approve_tools,
            ));
        }
        None
    }

    #[must_use]
    pub fn live_sessions_referencing_role(&self, role_id: RoleId) -> Vec<SessionId> {
        self.sessions
            .iter()
            .filter(|s| s.permission_role_ids.contains(&role_id))
            .map(|s| s.id)
            .collect()
    }

    #[must_use]
    pub fn role_usage_counts(&self, role_id: RoleId) -> RoleUsageCounts {
        RoleUsageCounts {
            live_sessions: self
                .sessions
                .iter()
                .filter(|s| s.permission_role_ids.contains(&role_id))
                .count(),
            suspended_sessions: self
                .suspended_sessions
                .iter()
                .filter(|s| s.session.permission_role_ids.contains(&role_id))
                .count(),
            profiles: self
                .profiles
                .iter()
                .filter(|p| p.permission_role_ids.contains(&role_id))
                .count(),
        }
    }

    pub fn add_profile(&mut self, mut profile: SessionProfile) {
        profile.notify_on = dedup_attention_states(profile.notify_on);
        profile.auto_approve_tools =
            crate::normalize_auto_approve_tools(profile.auto_approve_tools);
        profile.permission_role_ids = dedup_role_ids(profile.permission_role_ids);
        self.profiles.push(profile);
    }

    pub fn update_profile(&mut self, mut profile: SessionProfile) -> bool {
        let Some(existing) = self.profiles.iter_mut().find(|p| p.id == profile.id) else {
            return false;
        };
        profile.notify_on = dedup_attention_states(profile.notify_on);
        profile.auto_approve_tools =
            crate::normalize_auto_approve_tools(profile.auto_approve_tools);
        profile.permission_role_ids = dedup_role_ids(profile.permission_role_ids);
        *existing = profile;
        true
    }

    pub fn remove_profile(&mut self, id: ProfileId) -> bool {
        let Some(pos) = self.profiles.iter().position(|p| p.id == id) else {
            return false;
        };
        self.profiles.remove(pos);
        for profile in &mut self.profiles {
            profile.allowed_spawn_profiles.retain(|pid| *pid != id);
        }
        true
    }

    pub fn remove_workspace(&mut self, workspace_id: WorkspaceId) -> Result<(), DomainError> {
        let Some(pos) = self.workspaces.iter().position(|w| w.id() == workspace_id) else {
            return Err(DomainError::WorkspaceNotFound {
                workspace: workspace_id,
            });
        };
        self.sessions.retain(|s| s.workspace_id != workspace_id);
        if let Some(active) = self.registry.active_session() {
            if !self.sessions.iter().any(|s| s.id == active) {
                self.registry
                    .set_active_session(self.sessions.first().map(|s| s.id));
            }
        }
        self.navigation_contexts
            .retain(|c| c.workspace_id() != workspace_id);
        self.recoverable_sessions
            .retain(|r| r.workspace_id != workspace_id);
        self.suspended_sessions
            .retain(|s| s.session.workspace_id != workspace_id);
        self.workspaces.remove(pos);
        Ok(())
    }

    #[must_use]
    pub fn boot_id(&self) -> Option<&str> {
        self.boot_id.as_deref()
    }

    #[must_use]
    pub fn recoverable_sessions(&self) -> &[RecoverableSession] {
        &self.recoverable_sessions
    }

    /// Detects a host reboot (`current_boot_id != self.boot_id`) and moves any persisted
    /// sessions into `recoverable_sessions` without losing earlier un-acted entries on double reboot.
    pub fn archive_sessions_for_reboot(&mut self, current_boot_id: impl Into<String>) -> bool {
        let next = current_boot_id.into();
        let trimmed = next.trim();
        if trimmed.is_empty() || self.boot_id.as_deref() == Some(trimmed) {
            return false;
        }
        let had_prev_boot = self.boot_id.is_some();
        self.boot_id = Some(trimmed.to_owned());
        if had_prev_boot && !self.sessions.is_empty() {
            let mut seen: HashSet<SessionId> =
                self.recoverable_sessions.iter().map(|r| r.id).collect();
            for meta in self.sessions.drain(..) {
                if seen.insert(meta.id) {
                    self.recoverable_sessions
                        .push(RecoverableSession::from(&meta));
                }
            }
            self.registry.set_active_session(None);
        }
        true
    }

    pub fn take_recoverable_session(&mut self, id: SessionId) -> Option<RecoverableSession> {
        let pos = self.recoverable_sessions.iter().position(|r| r.id == id)?;
        Some(self.recoverable_sessions.remove(pos))
    }

    pub fn discard_recoverable_sessions(&mut self, ids: Option<&[SessionId]>) -> usize {
        let before = self.recoverable_sessions.len();
        match ids {
            None => self.recoverable_sessions.clear(),
            Some(targets) => {
                let target_set: HashSet<SessionId> = targets.iter().copied().collect();
                self.recoverable_sessions
                    .retain(|r| !target_set.contains(&r.id));
            }
        }
        before.saturating_sub(self.recoverable_sessions.len())
    }

    #[must_use]
    pub fn workspaces(&self) -> &[Workspace] {
        &self.workspaces
    }

    #[must_use]
    pub fn sessions(&self) -> &[SessionMetadata] {
        &self.sessions
    }

    #[must_use]
    pub const fn registry(&self) -> &SessionRegistry {
        &self.registry
    }

    pub fn registry_mut(&mut self) -> &mut SessionRegistry {
        &mut self.registry
    }

    pub fn add_workspace(&mut self, workspace: Workspace) -> Result<(), DomainError> {
        if self.workspaces.iter().any(|w| w.id() == workspace.id()) {
            return Err(DomainError::DuplicateWorkspaceId {
                workspace: workspace.id(),
            });
        }
        if let Some(bc_id) = workspace.default_browsing_context_id() {
            if self.browsing_context(bc_id).is_none() {
                return Err(DomainError::BrowsingContextNotFound {
                    context: bc_id.clone(),
                });
            }
        }
        let ws_id = workspace.id();
        self.workspaces.push(workspace);
        if !self
            .navigation_contexts
            .iter()
            .any(|c| c.workspace_id() == ws_id)
        {
            self.navigation_contexts.push(NavigationContext::new(ws_id));
        }
        Ok(())
    }

    pub fn set_workspace_default_browsing_context(
        &mut self,
        workspace_id: WorkspaceId,
        bctx_id: Option<BrowsingContextId>,
    ) -> Result<(), DomainError> {
        if let Some(ref id) = bctx_id {
            if self.browsing_context(id).is_none() {
                return Err(DomainError::BrowsingContextNotFound {
                    context: id.clone(),
                });
            }
        }
        let Some(ws) = self.find_workspace_mut(workspace_id) else {
            return Err(DomainError::WorkspaceNotFound {
                workspace: workspace_id,
            });
        };
        ws.set_default_browsing_context_id(bctx_id);
        Ok(())
    }

    #[must_use]
    pub fn find_workspace(&self, workspace_id: WorkspaceId) -> Option<&Workspace> {
        self.workspaces.iter().find(|w| w.id() == workspace_id)
    }

    pub fn find_workspace_mut(&mut self, workspace_id: WorkspaceId) -> Option<&mut Workspace> {
        self.workspaces.iter_mut().find(|w| w.id() == workspace_id)
    }

    /// Registers a new session with a fresh named `NavigationContext` (named after the session).
    pub fn register_session(
        &mut self,
        session_id: SessionId,
        workspace_id: WorkspaceId,
        name: impl Into<String>,
        command: impl Into<String>,
    ) -> Result<NavigationContextId, DomainError> {
        let name = name.into();
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(DomainError::EmptySessionName);
        }
        let nav_id = self.create_navigation_context(trimmed, workspace_id)?;
        if let Err(err) =
            self.register_session_in_context(session_id, workspace_id, nav_id, trimmed, command)
        {
            let _ = self.delete_navigation_context(nav_id);
            return Err(err);
        }
        Ok(nav_id)
    }

    /// Registers a new session attached to an existing `NavigationContextId` in `workspace_id`.
    pub fn register_session_in_context(
        &mut self,
        session_id: SessionId,
        workspace_id: WorkspaceId,
        navigation_context_id: NavigationContextId,
        name: impl Into<String>,
        command: impl Into<String>,
    ) -> Result<(), DomainError> {
        if self.find_workspace(workspace_id).is_none() {
            return Err(DomainError::WorkspaceNotFound {
                workspace: workspace_id,
            });
        }
        let name = name.into();
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(DomainError::EmptySessionName);
        }
        if self.sessions.iter().any(|s| s.id == session_id)
            || self
                .suspended_sessions
                .iter()
                .any(|s| s.session.id == session_id)
        {
            return Err(DomainError::DuplicateSessionId {
                session: session_id,
            });
        }
        let Some(ctx) = self.navigation_context(navigation_context_id) else {
            return Err(DomainError::NavigationContextNotFound {
                context: navigation_context_id,
            });
        };
        if ctx.workspace_id() != workspace_id {
            return Err(DomainError::CrossWorkspaceContextLink {
                session: session_id,
                context: navigation_context_id,
            });
        }
        self.sessions.push(SessionMetadata {
            id: session_id,
            workspace_id,
            navigation_context_id,
            name: trimmed.to_owned(),
            label: None,
            kind: SessionKind::Tmux,
            acp: None,
            command: command.into(),
            tmux_target: session_id.tmux_name(),
            attention: AttentionState::Idle,
            mouse_mode: true,
            supports_image_paste: false,
            image_paste_mode: crate::ImagePasteMode::Auto,
            agent: crate::AgentBehavior::default(),
            argv: Vec::new(),
            working_dir: None,
            env: HashMap::new(),
            resume_id: None,
            notify_on: default_notify_on(),
            allowed_spawn_profiles: Vec::new(),
            auto_approve_tools: Vec::new(),
            permission_role_ids: Vec::new(),
            profile_id: None,
            parent_session_id: None,
            spawn_depth: 0,
            spawn_state: None,
            cap_handle: None,
            spawn_ttl_secs: None,
        });
        self.registry.set_active_session(Some(session_id));
        Ok(())
    }

    pub fn register_acp_session(
        &mut self,
        session_id: SessionId,
        workspace_id: WorkspaceId,
        name: impl Into<String>,
        acp: AcpProfileConfig,
    ) -> Result<NavigationContextId, DomainError> {
        let name = name.into();
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(DomainError::EmptySessionName);
        }
        let nav_id = self.create_navigation_context(trimmed, workspace_id)?;
        if let Err(err) =
            self.register_acp_session_in_context(session_id, workspace_id, nav_id, trimmed, acp)
        {
            let _ = self.delete_navigation_context(nav_id);
            return Err(err);
        }
        Ok(nav_id)
    }

    pub fn register_acp_session_in_context(
        &mut self,
        session_id: SessionId,
        workspace_id: WorkspaceId,
        navigation_context_id: NavigationContextId,
        name: impl Into<String>,
        acp: AcpProfileConfig,
    ) -> Result<(), DomainError> {
        if self.find_workspace(workspace_id).is_none() {
            return Err(DomainError::WorkspaceNotFound {
                workspace: workspace_id,
            });
        }
        let name = name.into();
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(DomainError::EmptySessionName);
        }
        if self.sessions.iter().any(|s| s.id == session_id)
            || self
                .suspended_sessions
                .iter()
                .any(|s| s.session.id == session_id)
        {
            return Err(DomainError::DuplicateSessionId {
                session: session_id,
            });
        }
        let Some(ctx) = self.navigation_context(navigation_context_id) else {
            return Err(DomainError::NavigationContextNotFound {
                context: navigation_context_id,
            });
        };
        if ctx.workspace_id() != workspace_id {
            return Err(DomainError::CrossWorkspaceContextLink {
                session: session_id,
                context: navigation_context_id,
            });
        }
        let command = acp.display_command();
        self.sessions.push(SessionMetadata {
            id: session_id,
            workspace_id,
            navigation_context_id,
            name: trimmed.to_owned(),
            label: None,
            kind: SessionKind::Acp,
            acp: Some(acp),
            command,
            tmux_target: String::new(),
            attention: AttentionState::Idle,
            mouse_mode: true,
            supports_image_paste: false,
            image_paste_mode: crate::ImagePasteMode::Disabled,
            agent: crate::AgentBehavior::default(),
            argv: Vec::new(),
            working_dir: None,
            env: HashMap::new(),
            resume_id: None,
            notify_on: vec![
                AttentionState::NeedsInput,
                AttentionState::Idle,
                AttentionState::Errored,
            ],
            allowed_spawn_profiles: Vec::new(),
            auto_approve_tools: Vec::new(),
            permission_role_ids: Vec::new(),
            profile_id: None,
            parent_session_id: None,
            spawn_depth: 0,
            spawn_state: None,
            cap_handle: None,
            spawn_ttl_secs: None,
        });
        self.registry.set_active_session(Some(session_id));
        Ok(())
    }

    /// Switches active focus to `session_id` and returns its attached `NavigationContext`.
    pub fn switch_session(
        &mut self,
        session_id: SessionId,
    ) -> Result<&NavigationContext, DomainError> {
        let Some(nav_id) = self
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .map(|s| s.navigation_context_id)
        else {
            return Err(DomainError::SessionNotFound {
                session: session_id,
            });
        };
        self.registry.set_active_session(Some(session_id));
        self.navigation_context(nav_id)
            .ok_or(DomainError::NavigationContextNotFound { context: nav_id })
    }

    pub fn set_session_options(
        &mut self,
        session_id: SessionId,
        label: Option<String>,
        mouse_mode: bool,
    ) -> Result<(), DomainError> {
        let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) else {
            return Err(DomainError::SessionNotFound {
                session: session_id,
            });
        };
        meta.label = label.and_then(|s| {
            let t = s.trim().to_owned();
            if t.is_empty() {
                None
            } else {
                Some(t)
            }
        });
        meta.mouse_mode = mouse_mode;
        Ok(())
    }

    pub fn set_session_image_paste(
        &mut self,
        session_id: SessionId,
        supports_image_paste: bool,
        image_paste_mode: crate::ImagePasteMode,
    ) -> Result<(), DomainError> {
        let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) else {
            return Err(DomainError::SessionNotFound {
                session: session_id,
            });
        };
        meta.supports_image_paste = supports_image_paste;
        meta.image_paste_mode = image_paste_mode;
        Ok(())
    }

    pub fn update_session_acp_config(
        &mut self,
        session_id: SessionId,
        model: Option<String>,
        mode: Option<String>,
        thought_level: Option<String>,
    ) -> Result<(), DomainError> {
        let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) else {
            return Err(DomainError::SessionNotFound {
                session: session_id,
            });
        };
        let Some(acp) = meta.acp.as_mut() else {
            return Err(DomainError::SessionNotFound {
                session: session_id,
            });
        };
        if model.is_some() {
            acp.default_model = model;
        }
        if mode.is_some() {
            acp.default_mode = mode;
        }
        if thought_level.is_some() {
            acp.default_thought_level = thought_level;
        }
        Ok(())
    }

    pub fn set_session_agent_behavior(
        &mut self,
        session_id: SessionId,
        agent: crate::AgentBehavior,
    ) -> Result<(), DomainError> {
        let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) else {
            return Err(DomainError::SessionNotFound {
                session: session_id,
            });
        };
        meta.agent = agent;
        Ok(())
    }

    pub fn set_session_notify_on(
        &mut self,
        session_id: SessionId,
        notify_on: Vec<AttentionState>,
    ) -> Result<(), DomainError> {
        let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) else {
            return Err(DomainError::SessionNotFound {
                session: session_id,
            });
        };
        meta.notify_on = dedup_attention_states(notify_on);
        Ok(())
    }

    pub fn set_session_allowed_spawn_profiles(
        &mut self,
        session_id: SessionId,
        allowed: Vec<ProfileId>,
    ) -> Result<(), DomainError> {
        let mut deduped = Vec::with_capacity(allowed.len());
        for pid in allowed {
            if !deduped.contains(&pid) {
                deduped.push(pid);
            }
        }
        if let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) {
            meta.allowed_spawn_profiles = deduped;
            return Ok(());
        }
        if let Some(suspended) = self
            .suspended_sessions
            .iter_mut()
            .find(|s| s.session.id == session_id)
        {
            suspended.session.allowed_spawn_profiles = deduped;
            return Ok(());
        }
        Err(DomainError::SessionNotFound {
            session: session_id,
        })
    }

    pub fn set_session_profile_id(
        &mut self,
        session_id: SessionId,
        profile_id: Option<ProfileId>,
    ) -> Result<(), DomainError> {
        if let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) {
            meta.profile_id = profile_id;
            return Ok(());
        }
        if let Some(suspended) = self
            .suspended_sessions
            .iter_mut()
            .find(|s| s.session.id == session_id)
        {
            suspended.session.profile_id = profile_id;
            return Ok(());
        }
        Err(DomainError::SessionNotFound {
            session: session_id,
        })
    }

    pub fn set_session_auto_approve_tools(
        &mut self,
        session_id: SessionId,
        tools: Vec<String>,
    ) -> Result<(), DomainError> {
        let normalized = crate::normalize_auto_approve_tools(tools);
        if let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) {
            meta.auto_approve_tools = normalized;
            return Ok(());
        }
        if let Some(suspended) = self
            .suspended_sessions
            .iter_mut()
            .find(|s| s.session.id == session_id)
        {
            suspended.session.auto_approve_tools = normalized;
            return Ok(());
        }
        Err(DomainError::SessionNotFound {
            session: session_id,
        })
    }

    pub fn set_session_resume_id(
        &mut self,
        session_id: SessionId,
        resume_id: Option<String>,
    ) -> Result<(), DomainError> {
        let normalized = resume_id.and_then(|s| {
            let t = s.trim().to_owned();
            if t.is_empty() {
                None
            } else {
                Some(t)
            }
        });
        if let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) {
            meta.resume_id = normalized;
            return Ok(());
        }
        if let Some(suspended) = self
            .suspended_sessions
            .iter_mut()
            .find(|s| s.session.id == session_id)
        {
            suspended.session.resume_id = normalized;
            return Ok(());
        }
        Err(DomainError::SessionNotFound {
            session: session_id,
        })
    }

    pub fn add_session_auto_approve_tool(
        &mut self,
        session_id: SessionId,
        tool_kind: &str,
    ) -> Result<Vec<String>, DomainError> {
        let normalized = crate::normalize_auto_approve_tools(vec![tool_kind.to_owned()]);
        if let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) {
            for t in normalized {
                if let Some(key) = crate::shell_policy::shell_rule_prefix_key(&t) {
                    meta.auto_approve_tools.retain(|e| {
                        crate::shell_policy::shell_rule_prefix_key(e).as_deref()
                            != Some(key.as_str())
                    });
                }
                if !meta.auto_approve_tools.contains(&t) {
                    meta.auto_approve_tools.push(t);
                }
            }
            return Ok(meta.auto_approve_tools.clone());
        }
        if let Some(suspended) = self
            .suspended_sessions
            .iter_mut()
            .find(|s| s.session.id == session_id)
        {
            for t in normalized {
                if let Some(key) = crate::shell_policy::shell_rule_prefix_key(&t) {
                    suspended.session.auto_approve_tools.retain(|e| {
                        crate::shell_policy::shell_rule_prefix_key(e).as_deref()
                            != Some(key.as_str())
                    });
                }
                if !suspended.session.auto_approve_tools.contains(&t) {
                    suspended.session.auto_approve_tools.push(t);
                }
            }
            return Ok(suspended.session.auto_approve_tools.clone());
        }
        Err(DomainError::SessionNotFound {
            session: session_id,
        })
    }

    pub fn add_profile_auto_approve_tool(
        &mut self,
        profile_id: ProfileId,
        tool_kind: &str,
    ) -> Option<Vec<String>> {
        let profile = self.profiles.iter_mut().find(|p| p.id == profile_id)?;
        let normalized = crate::normalize_auto_approve_tools(vec![tool_kind.to_owned()]);
        for t in normalized {
            if let Some(key) = crate::shell_policy::shell_rule_prefix_key(&t) {
                profile.auto_approve_tools.retain(|e| {
                    crate::shell_policy::shell_rule_prefix_key(e).as_deref() != Some(key.as_str())
                });
            }
            if !profile.auto_approve_tools.contains(&t) {
                profile.auto_approve_tools.push(t);
            }
        }
        Some(profile.auto_approve_tools.clone())
    }

    pub fn set_session_spawn_lineage(
        &mut self,
        session_id: SessionId,
        parent_session_id: Option<SessionId>,
        spawn_depth: u8,
        spawn_state: Option<crate::SpawnState>,
        cap_handle: Option<String>,
        spawn_ttl_secs: Option<u64>,
    ) -> Result<(), DomainError> {
        let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) else {
            return Err(DomainError::SessionNotFound {
                session: session_id,
            });
        };
        meta.parent_session_id = parent_session_id;
        meta.spawn_depth = spawn_depth;
        meta.spawn_state = spawn_state;
        meta.cap_handle = cap_handle;
        meta.spawn_ttl_secs = spawn_ttl_secs;
        Ok(())
    }

    pub fn set_session_spawn_state(
        &mut self,
        session_id: SessionId,
        spawn_state: Option<crate::SpawnState>,
    ) -> Result<(), DomainError> {
        let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) else {
            return Err(DomainError::SessionNotFound {
                session: session_id,
            });
        };
        meta.spawn_state = spawn_state;
        Ok(())
    }

    pub fn update_session_runtime_settings(
        &mut self,
        session_id: SessionId,
        settings: crate::SessionRuntimeSettings,
    ) -> Result<(), DomainError> {
        let deduped_notify = dedup_attention_states(settings.notify_on);
        if let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) {
            meta.supports_image_paste = settings.supports_image_paste;
            meta.image_paste_mode = settings.image_paste_mode;
            meta.agent.resume_argv = settings.resume_argv;
            meta.agent.detect_fd_globs = settings.detect_fd_globs;
            meta.agent.needs_input_title_cues = settings.needs_input_title_cues;
            meta.agent.working_title_cues = settings.working_title_cues;
            meta.agent.ready_title_cues = settings.ready_title_cues;
            meta.agent.bell_action = settings.bell_action;
            meta.agent.detect_pane_activity = settings.detect_pane_activity;
            meta.agent.detect_idle_silence = settings.detect_idle_silence;
            meta.agent.exit_policy = settings.exit_policy;
            meta.notify_on = deduped_notify;
            return Ok(());
        }
        if let Some(suspended) = self
            .suspended_sessions
            .iter_mut()
            .find(|s| s.session.id == session_id)
        {
            suspended.session.supports_image_paste = settings.supports_image_paste;
            suspended.session.image_paste_mode = settings.image_paste_mode;
            suspended.session.agent.resume_argv = settings.resume_argv;
            suspended.session.agent.detect_fd_globs = settings.detect_fd_globs;
            suspended.session.agent.needs_input_title_cues = settings.needs_input_title_cues;
            suspended.session.agent.working_title_cues = settings.working_title_cues;
            suspended.session.agent.ready_title_cues = settings.ready_title_cues;
            suspended.session.agent.bell_action = settings.bell_action;
            suspended.session.agent.detect_pane_activity = settings.detect_pane_activity;
            suspended.session.agent.detect_idle_silence = settings.detect_idle_silence;
            suspended.session.agent.exit_policy = settings.exit_policy;
            suspended.session.notify_on = deduped_notify;
            return Ok(());
        }
        Err(DomainError::SessionNotFound {
            session: session_id,
        })
    }

    #[must_use]
    pub fn suspended_sessions(&self) -> &[SuspendedSession] {
        &self.suspended_sessions
    }

    pub fn suspend_session(
        &mut self,
        session_id: SessionId,
        suspended_at: u64,
    ) -> Result<SuspendedSession, DomainError> {
        let Some(pos) = self.sessions.iter().position(|s| s.id == session_id) else {
            return Err(DomainError::SessionNotFound {
                session: session_id,
            });
        };
        let meta = self.sessions.remove(pos);
        if self.registry.active_session() == Some(session_id) {
            self.registry
                .set_active_session(self.sessions.first().map(|s| s.id));
        }
        let suspended = SuspendedSession {
            session: RecoverableSession::from(&meta),
            suspended_at,
        };
        self.suspended_sessions.push(suspended.clone());
        Ok(suspended)
    }

    /// Auto-suspends any persisted live session whose `tmux_target` is missing on startup
    /// (e.g. after desktop logout/re-login or tmux server crash on the same boot).
    pub fn suspend_missing_sessions(
        &mut self,
        live_tmux_names: &[String],
        live_acp_ids: &HashSet<SessionId>,
        suspended_at: u64,
    ) -> usize {
        let missing: Vec<SessionId> = self
            .sessions
            .iter()
            .filter(|s| match s.kind {
                SessionKind::Acp => !live_acp_ids.contains(&s.id),
                SessionKind::Tmux => !live_tmux_names.iter().any(|live| live == &s.tmux_target),
            })
            .map(|s| s.id)
            .collect();
        let mut moved = 0_usize;
        for sid in missing {
            if self.suspend_session(sid, suspended_at).is_ok() {
                moved = moved.saturating_add(1);
            }
        }
        moved
    }

    pub fn suspend_acp_sessions_on_startup(
        &mut self,
        live_acp_ids: &HashSet<SessionId>,
        suspended_at: u64,
    ) -> usize {
        let acp_ids: Vec<SessionId> = self
            .sessions
            .iter()
            .filter(|s| s.kind == SessionKind::Acp && !live_acp_ids.contains(&s.id))
            .map(|s| s.id)
            .collect();
        let mut moved = 0_usize;
        for sid in acp_ids {
            if self.suspend_session(sid, suspended_at).is_ok() {
                moved = moved.saturating_add(1);
            }
        }
        moved
    }

    pub fn take_suspended_session(&mut self, session_id: SessionId) -> Option<SuspendedSession> {
        let pos = self
            .suspended_sessions
            .iter()
            .position(|s| s.session.id == session_id)?;
        Some(self.suspended_sessions.remove(pos))
    }

    pub fn restore_suspended_session(&mut self, suspended: SuspendedSession) {
        if !self
            .suspended_sessions
            .iter()
            .any(|s| s.session.id == suspended.session.id)
        {
            self.suspended_sessions.push(suspended);
        }
    }

    pub fn remove_suspended_session(&mut self, session_id: SessionId) -> Option<SuspendedSession> {
        self.take_suspended_session(session_id)
    }

    /// Garbage-collects `ctx_id` only if it has 0 live, suspended, or recoverable sessions,
    /// 0 open tabs, and is not the last navigation context in its workspace.
    pub fn gc_empty_context_if_unused(&mut self, ctx_id: NavigationContextId) -> bool {
        let Some(ctx) = self.navigation_contexts.iter().find(|c| c.id() == ctx_id) else {
            return false;
        };
        if !ctx.tabs().is_empty() {
            return false;
        }
        let in_use = self
            .sessions
            .iter()
            .any(|s| s.navigation_context_id == ctx_id)
            || self
                .suspended_sessions
                .iter()
                .any(|s| s.session.navigation_context_id == ctx_id)
            || self
                .recoverable_sessions
                .iter()
                .any(|r| r.navigation_context_id == ctx_id);
        if in_use {
            return false;
        }
        let ws_id = ctx.workspace_id();
        let ws_ctx_count = self
            .navigation_contexts
            .iter()
            .filter(|c| c.workspace_id() == ws_id)
            .count();
        if ws_ctx_count <= 1 {
            return false;
        }
        self.navigation_contexts.retain(|c| c.id() != ctx_id);
        true
    }

    /// One-shot migration backfilling legacy `agy` and `gemini` profiles, live sessions,
    /// and recoverable sessions that predate profile-fused `AgentBehavior`.
    pub fn migrate_legacy_agent_configs(&mut self) -> bool {
        fn bin_name(command: &str, argv: &[String]) -> String {
            let first = argv
                .first()
                .map(String::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(command)
                .split_whitespace()
                .next()
                .unwrap_or("");
            first.rsplit('/').next().unwrap_or(first).to_owned()
        }

        fn apply_legacy_migration(
            command: &str,
            argv: &[String],
            agent: &mut crate::AgentBehavior,
            supports_image_paste: &mut bool,
            image_paste_mode: &mut crate::ImagePasteMode,
        ) -> bool {
            let bin = bin_name(command, argv);
            let mut updated = false;
            if agent.is_empty() {
                if bin == "agy" {
                    *agent = crate::AgentBehavior::agy();
                    *supports_image_paste = true;
                    *image_paste_mode = crate::ImagePasteMode::BracketedPath;
                    updated = true;
                } else if bin == "gemini" {
                    *agent = crate::AgentBehavior::gemini();
                    *supports_image_paste = true;
                    *image_paste_mode = crate::ImagePasteMode::AtPath;
                    updated = true;
                }
            }
            if *supports_image_paste && *image_paste_mode == crate::ImagePasteMode::Auto {
                *image_paste_mode = if bin == "gemini" {
                    crate::ImagePasteMode::AtPath
                } else {
                    crate::ImagePasteMode::BracketedPath
                };
                updated = true;
            }
            updated
        }

        let mut changed = false;
        for prof in &mut self.profiles {
            if prof.kind != SessionKind::Tmux {
                continue;
            }
            if apply_legacy_migration(
                &prof.command,
                &[],
                &mut prof.agent,
                &mut prof.supports_image_paste,
                &mut prof.image_paste_mode,
            ) {
                changed = true;
            }
        }
        for sess in &mut self.sessions {
            if sess.kind != SessionKind::Tmux {
                continue;
            }
            if apply_legacy_migration(
                &sess.command,
                &sess.argv,
                &mut sess.agent,
                &mut sess.supports_image_paste,
                &mut sess.image_paste_mode,
            ) {
                changed = true;
            }
        }
        for rec in &mut self.recoverable_sessions {
            if rec.kind != SessionKind::Tmux {
                continue;
            }
            if apply_legacy_migration(
                &rec.command,
                &rec.argv,
                &mut rec.agent,
                &mut rec.supports_image_paste,
                &mut rec.image_paste_mode,
            ) {
                changed = true;
            }
        }
        for susp in &mut self.suspended_sessions {
            if susp.session.kind != SessionKind::Tmux {
                continue;
            }
            if apply_legacy_migration(
                &susp.session.command,
                &susp.session.argv,
                &mut susp.session.agent,
                &mut susp.session.supports_image_paste,
                &mut susp.session.image_paste_mode,
            ) {
                changed = true;
            }
        }
        changed
    }

    pub fn set_session_env(
        &mut self,
        session_id: SessionId,
        env: HashMap<String, String>,
    ) -> Result<(), DomainError> {
        if let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) {
            meta.env = env;
            return Ok(());
        }
        if let Some(s) = self
            .suspended_sessions
            .iter_mut()
            .find(|s| s.session.id == session_id)
        {
            s.session.env = env;
            return Ok(());
        }
        Err(DomainError::SessionNotFound {
            session: session_id,
        })
    }

    pub fn set_session_launch_metadata(
        &mut self,
        session_id: SessionId,
        argv: Vec<String>,
        working_dir: Option<String>,
        env: HashMap<String, String>,
        resume_id: Option<String>,
    ) -> Result<(), DomainError> {
        let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) else {
            return Err(DomainError::SessionNotFound {
                session: session_id,
            });
        };
        meta.argv = argv;
        meta.working_dir = working_dir.and_then(|s| {
            let t = s.trim().to_owned();
            if t.is_empty() {
                None
            } else {
                Some(t)
            }
        });
        meta.env = env;
        meta.resume_id = resume_id.and_then(|s| {
            let t = s.trim().to_owned();
            if t.is_empty() {
                None
            } else {
                Some(t)
            }
        });
        Ok(())
    }

    /// Updates live-discovered `working_dir` and/or `resume_id` only when changed.
    pub fn update_session_runtime_tracking(
        &mut self,
        session_id: SessionId,
        working_dir: Option<String>,
        resume_id: Option<String>,
    ) -> Result<bool, DomainError> {
        let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) else {
            return Err(DomainError::SessionNotFound {
                session: session_id,
            });
        };
        let mut changed = false;
        if let Some(dir) = working_dir
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
        {
            if meta.working_dir.as_deref() != Some(dir.as_str()) {
                meta.working_dir = Some(dir);
                changed = true;
            }
        }
        if let Some(rid) = resume_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
        {
            if meta.resume_id.as_deref() != Some(rid.as_str()) {
                meta.resume_id = Some(rid);
                changed = true;
            }
        }
        Ok(changed)
    }

    /// Updates `attention` for `session_id`, returning `Some(previous)` if it changed.
    pub fn set_session_attention(
        &mut self,
        session_id: SessionId,
        attention: AttentionState,
    ) -> Result<Option<AttentionState>, DomainError> {
        let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) else {
            return Err(DomainError::SessionNotFound {
                session: session_id,
            });
        };
        if meta.attention == attention {
            return Ok(None);
        }
        let previous = meta.attention;
        meta.attention = attention;
        Ok(Some(previous))
    }

    pub fn rename_session(
        &mut self,
        session_id: SessionId,
        new_name: impl Into<String>,
    ) -> Result<(), DomainError> {
        let new_name = new_name.into();
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err(DomainError::EmptySessionName);
        }
        let Some(meta) = self.sessions.iter_mut().find(|s| s.id == session_id) else {
            return Err(DomainError::SessionNotFound {
                session: session_id,
            });
        };
        meta.name = trimmed.to_owned();
        Ok(())
    }

    pub fn remove_session(&mut self, session_id: SessionId) -> Result<(), DomainError> {
        let Some(pos) = self.sessions.iter().position(|s| s.id == session_id) else {
            return Err(DomainError::SessionNotFound {
                session: session_id,
            });
        };
        self.sessions.remove(pos);
        if self.registry.active_session() == Some(session_id) {
            self.registry
                .set_active_session(self.sessions.first().map(|s| s.id));
        }
        Ok(())
    }
}

pub fn dedup_attention_states(states: Vec<AttentionState>) -> Vec<AttentionState> {
    let mut out = Vec::with_capacity(states.len());
    for st in states {
        if !out.contains(&st) {
            out.push(st);
        }
    }
    out
}

#[cfg(test)]
mod permission_role_tests {
    use super::*;
    use crate::shell_policy::{evaluate_shell_command, ShellEvalResult};
    use crate::{merge_effective_rules, normalize_effective_rules};

    #[test]
    fn role_crud_validation_and_cascade_delete() -> Result<(), Box<dyn std::error::Error>> {
        let mut state = CockpitState::new();
        let workspace = Workspace::new("ws", "/tmp")?;
        let ws = workspace.id();
        state.add_workspace(workspace)?;
        let sid = SessionId::new();
        let susp_id = SessionId::new();
        let rec_id = SessionId::new();
        let _nav = state.register_session(sid, ws, "live", "sh")?;
        let _nav2 = state.register_session(susp_id, ws, "susp", "sh")?;
        state.suspend_session(susp_id, 100)?;
        let _nav3 = state.register_session(rec_id, ws, "rec", "sh")?;

        let role_id = RoleId::new();
        let err_empty = state.create_permission_role(PermissionRole {
            id: RoleId::new(),
            name: "   ".to_owned(),
            description: None,
            rules: Vec::new(),
        });
        assert!(matches!(
            err_empty,
            Err(DomainError::EmptyPermissionRoleName)
        ));

        let created = state.create_permission_role(PermissionRole {
            id: role_id,
            name: "Rust Dev".to_owned(),
            description: Some("Cargo and git".to_owned()),
            rules: vec!["shell:cargo".to_owned(), "shell:git status".to_owned()],
        })?;
        assert_eq!(created, role_id);

        let err_dup = state.create_permission_role(PermissionRole {
            id: role_id,
            name: "Dup".to_owned(),
            description: None,
            rules: Vec::new(),
        });
        assert!(matches!(
            err_dup,
            Err(DomainError::DuplicatePermissionRoleId { role }) if role == role_id
        ));

        let pid = ProfileId::new();
        state.add_profile(SessionProfile {
            id: pid,
            name: "dev".to_owned(),
            icon: "terminal".to_owned(),
            kind: SessionKind::Tmux,
            acp: None,
            command: "sh".to_owned(),
            args: Vec::new(),
            default_dir: None,
            env: HashMap::new(),
            mouse_mode: true,
            supports_image_paste: false,
            image_paste_mode: crate::ImagePasteMode::Auto,
            agent: crate::AgentBehavior::default(),
            notify_on: default_notify_on(),
            allowed_spawn_profiles: Vec::new(),
            auto_approve_tools: Vec::new(),
            permission_role_ids: vec![role_id, role_id],
        });
        assert_eq!(
            state
                .profiles()
                .iter()
                .find(|p| p.id == pid)
                .map(|p| p.permission_role_ids.clone()),
            Some(vec![role_id])
        );

        state.set_session_permission_role_ids(sid, vec![role_id, role_id])?;
        if let Some(s) = state
            .suspended_sessions
            .iter_mut()
            .find(|s| s.session.id == susp_id)
        {
            s.session.permission_role_ids = vec![role_id];
        }
        let mut rec = RecoverableSession::from(
            state
                .sessions()
                .iter()
                .find(|s| s.id == rec_id)
                .ok_or("missing rec session")?,
        );
        rec.permission_role_ids = vec![role_id];
        state.remove_session(rec_id)?;
        state.recoverable_sessions.push(rec);

        let counts = state.role_usage_counts(role_id);
        assert_eq!(counts.live_sessions, 1);
        assert_eq!(counts.suspended_sessions, 1);
        assert_eq!(counts.profiles, 1);

        let (updated_rules, affected) =
            state.add_role_auto_approve_tool(role_id, "?shell:cargo")?;
        assert_eq!(affected, vec![sid]);
        assert!(updated_rules.contains(&"?shell:cargo".to_owned()));
        assert!(!updated_rules.contains(&"shell:cargo".to_owned()));

        let affected_update = state.update_permission_role(PermissionRole {
            id: role_id,
            name: "Rust Dev Updated".to_owned(),
            description: None,
            rules: vec!["shell:cargo test".to_owned()],
        })?;
        assert_eq!(affected_update, vec![sid]);
        assert_eq!(
            state.permission_role(role_id).map(|r| r.name.as_str()),
            Some("Rust Dev Updated")
        );

        let affected_del = state.delete_permission_role(role_id)?;
        assert_eq!(affected_del, vec![sid]);
        assert!(state.permission_role(role_id).is_none());
        assert!(state
            .profiles()
            .iter()
            .find(|p| p.id == pid)
            .is_some_and(|p| p.permission_role_ids.is_empty()));
        assert!(state
            .sessions()
            .iter()
            .find(|s| s.id == sid)
            .is_some_and(|s| s.permission_role_ids.is_empty()));
        assert!(state
            .suspended_sessions()
            .iter()
            .find(|s| s.session.id == susp_id)
            .is_some_and(|s| s.session.permission_role_ids.is_empty()));
        assert!(state
            .recoverable_sessions()
            .iter()
            .find(|r| r.id == rec_id)
            .is_some_and(|r| r.permission_role_ids.is_empty()));
        Ok(())
    }

    #[test]
    fn merge_effective_rules_preserves_conflicting_modes_and_precedence() {
        let role_allow = vec!["shell:git".to_owned(), "shell:cargo".to_owned()];
        let role_ask = vec!["?shell:git".to_owned()];
        let direct_deny = vec!["!shell:git".to_owned()];

        let merged = merge_effective_rules(&[
            role_allow.as_slice(),
            role_ask.as_slice(),
            direct_deny.as_slice(),
        ]);
        assert!(merged.contains(&"shell:git".to_owned()));
        assert!(merged.contains(&"?shell:git".to_owned()));
        assert!(merged.contains(&"!shell:git".to_owned()));
        assert!(merged.contains(&"shell:cargo".to_owned()));

        assert_eq!(
            evaluate_shell_command("git status", &merged, None),
            ShellEvalResult::AutoReject {
                matched_rule: "!shell:git".to_owned()
            }
        );

        let ask_over_allow = merge_effective_rules(&[role_allow.as_slice(), role_ask.as_slice()]);
        assert_eq!(
            evaluate_shell_command("git status", &ask_over_allow, None),
            ShellEvalResult::Prompt
        );

        let deduped = normalize_effective_rules(vec![
            "shell:git".to_owned(),
            "SHELL:git".to_owned(),
            "?shell:git".to_owned(),
            "shell:git".to_owned(),
        ]);
        assert_eq!(
            deduped,
            vec!["shell:git".to_owned(), "?shell:git".to_owned()]
        );
    }

    fn make_test_profile(id: ProfileId, name: &str) -> SessionProfile {
        SessionProfile {
            id,
            name: name.to_owned(),
            icon: "terminal".to_owned(),
            kind: SessionKind::Tmux,
            acp: None,
            command: "sh".to_owned(),
            args: Vec::new(),
            default_dir: None,
            env: HashMap::new(),
            mouse_mode: true,
            supports_image_paste: false,
            image_paste_mode: crate::ImagePasteMode::Auto,
            agent: crate::AgentBehavior::default(),
            notify_on: default_notify_on(),
            allowed_spawn_profiles: Vec::new(),
            auto_approve_tools: Vec::new(),
            permission_role_ids: Vec::new(),
        }
    }

    #[test]
    fn session_mutators_cover_live_suspended_and_missing_paths(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut state = CockpitState::new();
        let workspace = Workspace::new("ws", "/tmp")?;
        let ws = workspace.id();
        state.add_workspace(workspace)?;

        let live_id = SessionId::new();
        let susp_id = SessionId::new();
        let missing_id = SessionId::new();
        let pid = ProfileId::new();
        let role_id = RoleId::new();
        let missing_role_id = RoleId::new();

        state.add_profile(make_test_profile(pid, "dev"));
        state.create_permission_role(PermissionRole {
            id: role_id,
            name: "Dev".to_owned(),
            description: None,
            rules: vec!["shell:cargo".to_owned()],
        })?;
        let _nav = state.register_session(live_id, ws, "live", "sh")?;
        let _nav2 = state.register_session(susp_id, ws, "susp", "sh")?;
        state.suspend_session(susp_id, 100)?;

        assert!(matches!(
            state.set_session_permission_role_ids(live_id, vec![missing_role_id]),
            Err(DomainError::PermissionRoleNotFound { role }) if role == missing_role_id
        ));
        assert_eq!(
            state.set_session_permission_role_ids(susp_id, vec![role_id, role_id])?,
            vec![role_id]
        );
        assert!(matches!(
            state.set_session_permission_role_ids(missing_id, vec![role_id]),
            Err(DomainError::SessionNotFound { session }) if session == missing_id
        ));
        assert!(state
            .effective_session_auto_approve_tools(susp_id)
            .is_some_and(|r| r.contains(&"shell:cargo".to_owned())));
        assert!(state
            .effective_session_auto_approve_tools(missing_id)
            .is_none());

        let profile_ref = state
            .profiles()
            .iter()
            .find(|p| p.id == pid)
            .ok_or("missing profile")?
            .clone();
        assert!(state
            .effective_profile_auto_approve_tools(&profile_ref)
            .is_empty());

        assert!(matches!(
            state.set_session_image_paste(missing_id, true, crate::ImagePasteMode::AtPath),
            Err(DomainError::SessionNotFound { session }) if session == missing_id
        ));
        state.set_session_image_paste(live_id, true, crate::ImagePasteMode::AtPath)?;

        assert!(matches!(
            state.update_session_acp_config(missing_id, Some("m".to_owned()), None, None),
            Err(DomainError::SessionNotFound { session }) if session == missing_id
        ));
        assert!(matches!(
            state.update_session_acp_config(live_id, Some("m".to_owned()), None, None),
            Err(DomainError::SessionNotFound { session }) if session == live_id
        ));

        assert!(matches!(
            state.set_session_agent_behavior(missing_id, crate::AgentBehavior::default()),
            Err(DomainError::SessionNotFound { session }) if session == missing_id
        ));
        state.set_session_agent_behavior(live_id, crate::AgentBehavior::agy())?;

        assert!(matches!(
            state.set_session_notify_on(missing_id, vec![AttentionState::NeedsInput]),
            Err(DomainError::SessionNotFound { session }) if session == missing_id
        ));
        state.set_session_notify_on(
            live_id,
            vec![AttentionState::NeedsInput, AttentionState::NeedsInput],
        )?;

        state.set_session_allowed_spawn_profiles(live_id, vec![pid, pid])?;
        state.set_session_allowed_spawn_profiles(susp_id, vec![pid, pid])?;
        assert!(matches!(
            state.set_session_allowed_spawn_profiles(missing_id, vec![pid]),
            Err(DomainError::SessionNotFound { session }) if session == missing_id
        ));

        state.set_session_profile_id(live_id, Some(pid))?;
        state.set_session_profile_id(susp_id, Some(pid))?;
        assert!(matches!(
            state.set_session_profile_id(missing_id, Some(pid)),
            Err(DomainError::SessionNotFound { session }) if session == missing_id
        ));

        state.set_session_auto_approve_tools(
            live_id,
            vec!["shell:cargo".to_owned(), "shell:ls".to_owned()],
        )?;
        state.set_session_auto_approve_tools(
            susp_id,
            vec!["shell:cargo".to_owned(), "shell:ls".to_owned()],
        )?;
        assert!(matches!(
            state.set_session_auto_approve_tools(missing_id, Vec::new()),
            Err(DomainError::SessionNotFound { session }) if session == missing_id
        ));

        state.set_session_resume_id(live_id, Some("  abc  ".to_owned()))?;
        state.set_session_resume_id(susp_id, Some("   ".to_owned()))?;
        assert!(matches!(
            state.set_session_resume_id(missing_id, None),
            Err(DomainError::SessionNotFound { session }) if session == missing_id
        ));

        let live_rules = state.add_session_auto_approve_tool(live_id, "?shell:ls")?;
        assert!(live_rules.contains(&"shell:cargo".to_owned()));
        assert!(live_rules.contains(&"?shell:ls".to_owned()));
        assert!(!live_rules.contains(&"shell:ls".to_owned()));
        let susp_rules = state.add_session_auto_approve_tool(susp_id, "!shell:ls")?;
        assert!(susp_rules.contains(&"shell:cargo".to_owned()));
        assert!(susp_rules.contains(&"!shell:ls".to_owned()));
        assert!(!susp_rules.contains(&"shell:ls".to_owned()));
        assert!(matches!(
            state.add_session_auto_approve_tool(missing_id, "shell:ls"),
            Err(DomainError::SessionNotFound { session }) if session == missing_id
        ));

        assert!(state
            .add_profile_auto_approve_tool(pid, "shell:git")
            .is_some_and(|r| r.contains(&"shell:git".to_owned())));
        assert!(state
            .add_profile_auto_approve_tool(pid, "?shell:git")
            .is_some_and(
                |r| r.contains(&"?shell:git".to_owned()) && !r.contains(&"shell:git".to_owned())
            ));
        assert!(state
            .add_profile_auto_approve_tool(ProfileId::new(), "shell:git")
            .is_none());

        state.set_session_spawn_lineage(
            live_id,
            None,
            1,
            Some(crate::SpawnState::Starting),
            Some("cap".to_owned()),
            Some(60),
        )?;
        assert!(matches!(
            state.set_session_spawn_lineage(missing_id, None, 0, None, None, None),
            Err(DomainError::SessionNotFound { session }) if session == missing_id
        ));
        state.set_session_spawn_state(live_id, Some(crate::SpawnState::Ready))?;
        assert!(matches!(
            state.set_session_spawn_state(missing_id, None),
            Err(DomainError::SessionNotFound { session }) if session == missing_id
        ));

        let settings = crate::SessionRuntimeSettings {
            supports_image_paste: true,
            image_paste_mode: crate::ImagePasteMode::BracketedPath,
            resume_argv: vec!["--resume".to_owned()],
            detect_fd_globs: Vec::new(),
            needs_input_title_cues: Vec::new(),
            working_title_cues: Vec::new(),
            ready_title_cues: Vec::new(),
            bell_action: None,
            detect_pane_activity: true,
            detect_idle_silence: false,
            exit_policy: crate::ExitCodePolicy::default(),
            notify_on: vec![AttentionState::NeedsInput, AttentionState::NeedsInput],
        };
        state.update_session_runtime_settings(live_id, settings.clone())?;
        state.update_session_runtime_settings(susp_id, settings.clone())?;
        assert!(matches!(
            state.update_session_runtime_settings(missing_id, settings),
            Err(DomainError::SessionNotFound { session }) if session == missing_id
        ));

        let mut env = HashMap::new();
        env.insert("KEY".to_owned(), "VAL".to_owned());
        state.set_session_env(live_id, env.clone())?;
        state.set_session_env(susp_id, env.clone())?;
        assert!(matches!(
            state.set_session_env(missing_id, env),
            Err(DomainError::SessionNotFound { session }) if session == missing_id
        ));

        state.set_session_launch_metadata(
            live_id,
            vec!["sh".to_owned()],
            Some("  ".to_owned()),
            HashMap::new(),
            Some("  ".to_owned()),
        )?;
        assert!(matches!(
            state.set_session_launch_metadata(missing_id, Vec::new(), None, HashMap::new(), None),
            Err(DomainError::SessionNotFound { session }) if session == missing_id
        ));

        assert!(state.update_session_runtime_tracking(
            live_id,
            Some("/tmp/a".to_owned()),
            Some("rid-1".to_owned())
        )?);
        assert!(!state.update_session_runtime_tracking(
            live_id,
            Some("/tmp/a".to_owned()),
            Some("rid-1".to_owned())
        )?);
        assert!(matches!(
            state.update_session_runtime_tracking(missing_id, None, None),
            Err(DomainError::SessionNotFound { session }) if session == missing_id
        ));

        assert_eq!(
            state.set_session_attention(live_id, AttentionState::NeedsInput)?,
            Some(AttentionState::Idle)
        );
        assert_eq!(
            state.set_session_attention(live_id, AttentionState::NeedsInput)?,
            None
        );
        assert!(matches!(
            state.set_session_attention(missing_id, AttentionState::Idle),
            Err(DomainError::SessionNotFound { session }) if session == missing_id
        ));

        assert!(matches!(
            state.rename_session(live_id, "   "),
            Err(DomainError::EmptySessionName)
        ));
        assert!(matches!(
            state.rename_session(missing_id, "ok"),
            Err(DomainError::SessionNotFound { session }) if session == missing_id
        ));
        state.rename_session(live_id, "renamed")?;

        assert!(matches!(
            state.remove_session(missing_id),
            Err(DomainError::SessionNotFound { session }) if session == missing_id
        ));
        Ok(())
    }

    #[test]
    fn permission_roles_getter_effective_profile_rules_and_duplicate_role_deserialization(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut state = CockpitState::new();
        state.ensure_default_acp_profiles();
        let role_id = RoleId::new();
        let role = PermissionRole {
            id: role_id,
            name: "reader".to_owned(),
            description: Some("read only".to_owned()),
            rules: vec!["read".to_owned()],
        };
        assert_eq!(state.create_permission_role(role.clone())?, role_id);
        assert_eq!(state.permission_roles().len(), 1);
        assert_eq!(
            state.permission_roles().first().map(|r| r.name.as_str()),
            Some("reader")
        );

        let mut profile = state
            .profiles()
            .first()
            .ok_or("missing seeded profile")?
            .clone();
        profile.permission_role_ids = vec![role_id];
        profile.auto_approve_tools = vec!["edit".to_owned()];
        assert_eq!(
            state.effective_profile_auto_approve_tools(&profile),
            vec!["read".to_owned(), "edit".to_owned()]
        );

        let make_raw = |roles: Vec<PermissionRole>| RawCockpitState {
            version: STATE_SCHEMA_VERSION,
            workspaces: Vec::new(),
            sessions: Vec::new(),
            registry: SessionRegistry::default(),
            profiles: Vec::new(),
            permission_roles: roles,
            profiles_seeded: false,
            navigation_contexts: Vec::new(),
            browsing_contexts: Vec::new(),
            boot_id: None,
            recoverable_sessions: Vec::new(),
            suspended_sessions: Vec::new(),
        };
        assert!(CockpitState::try_from(make_raw(vec![role.clone()])).is_ok());
        assert!(matches!(
            CockpitState::try_from(make_raw(vec![role.clone(), role])),
            Err(DomainError::DuplicatePermissionRoleId { role: id }) if id == role_id
        ));
        Ok(())
    }
}
