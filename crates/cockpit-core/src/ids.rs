//! Validated domain identifiers and URL types.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::DomainError;

macro_rules! uuid_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub struct $name(pub Uuid);

        impl $name {
            #[must_use]
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }
    };
}

uuid_id!(
    /// Unique identifier for a registered workspace folder.
    WorkspaceId
);
uuid_id!(
    /// Unique identifier for an Execution Session (compute plane).
    SessionId
);
uuid_id!(
    /// Unique identifier for a Navigation Context (UI layout plane).
    NavigationContextId
);
uuid_id!(
    /// Unique identifier for a connected client (desktop, tablet, or mobile).
    ClientId
);
uuid_id!(
    /// Unique identifier for an open tab inside a Navigation Context.
    TabId
);
uuid_id!(
    /// Unique identifier for a reusable Session Profile preset.
    ProfileId
);
uuid_id!(
    /// Unique identifier for a composable Permission Role.
    RoleId
);

impl SessionId {
    /// Deterministic tmux session name safe for private-socket targeting.
    #[must_use]
    pub fn tmux_name(self) -> String {
        format!("cockpit-{}", self.0.simple())
    }
}

/// Validated identifier for an isolated Browsing Context (`^[a-z0-9][a-z0-9-]{0,31}$`).
/// Rejects `.`, `/`, `..`, `@`, and uppercase characters to prevent path traversal
/// when mapping to `$XDG_STATE_HOME/cockpit/browsing-contexts/<id>/`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BrowsingContextId(String);

impl BrowsingContextId {
    pub fn new(raw: impl Into<String>) -> Result<Self, DomainError> {
        let s = raw.into();
        let bytes = s.as_bytes();
        let valid_len = bytes.len() <= 32;
        let valid_first = bytes
            .first()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        let valid_chars = bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-');
        if valid_len && valid_first && valid_chars {
            Ok(Self(s))
        } else {
            Err(DomainError::InvalidBrowsingContextId(s))
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for BrowsingContextId {
    type Error = DomainError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<BrowsingContextId> for String {
    fn from(id: BrowsingContextId) -> Self {
        id.0
    }
}

/// Validated `http://` or `https://` URL for a `TabKind::Web` tab.
/// Rejects `file://`, `chrome://`, `devtools://`, `javascript:`, `data:`,
/// control chars, whitespace, and embedded credentials (`user:pass@host`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct WebTabUrl(String);

impl WebTabUrl {
    pub fn new(raw: impl Into<String>) -> Result<Self, DomainError> {
        let trimmed = raw.into().trim().to_owned();
        if trimmed.len() > 2048 || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(DomainError::InvalidWebTabUrl(trimmed));
        }
        let rest = trimmed
            .strip_prefix("https://")
            .or_else(|| trimmed.strip_prefix("http://"))
            .ok_or_else(|| DomainError::InvalidWebTabUrl(trimmed.clone()))?;
        let authority = rest.split(['/', '?', '#', '\\']).next().unwrap_or("");
        if authority.is_empty() || authority.contains('@') {
            return Err(DomainError::InvalidWebTabUrl(trimmed));
        }
        Ok(Self(trimmed))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for WebTabUrl {
    type Error = DomainError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<WebTabUrl> for String {
    fn from(url: WebTabUrl) -> Self {
        url.0
    }
}
