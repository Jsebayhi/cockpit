//! External `systemd --user` plugin domain model.

use serde::{Deserialize, Serialize};

use crate::DomainError;

/// Validated `systemd --user` plugin identifier (`^[a-z0-9][a-z0-9-]{0,31}$`).
/// Rejects `.`, `/`, `..`, `@`, and uppercase characters to prevent path/template injection.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PluginId(String);

impl PluginId {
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
            Err(DomainError::InvalidPluginId(s))
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Mechanically constructs the allowlisted systemd user unit name.
    #[must_use]
    pub fn systemd_unit_name(&self) -> String {
        format!("cockpit-plugin-{}.service", self.0)
    }
}

impl TryFrom<String> for PluginId {
    type Error = DomainError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<PluginId> for String {
    fn from(id: PluginId) -> Self {
        id.0
    }
}

/// UI placement slot for an external plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PluginSlot {
    #[default]
    Ingress,
    Tool,
}

/// Algebraic lifecycle state of an external plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PluginState {
    #[default]
    Stopped,
    Starting,
    NeedsAction,
    Active,
    Error,
}

/// Schema for optional `$XDG_RUNTIME_DIR/cockpit/plugins/<id>.status.json` files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginStatusFile {
    pub state: PluginState,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub url_label: Option<String>,
}

impl PluginStatusFile {
    /// Sanitizes untrusted plugin status fields: caps lengths and rejects non-HTTP(S) URLs.
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.summary = self
            .summary
            .map(|s| s.trim().chars().take(160).collect::<String>())
            .filter(|s| !s.is_empty());
        self.url = self.url.map(|u| u.trim().to_owned()).filter(|u| {
            u.len() <= 512
                && !u.chars().any(|c| c.is_control() || c.is_whitespace())
                && u.strip_prefix("https://")
                    .or_else(|| u.strip_prefix("http://"))
                    .and_then(|rest| rest.split('/').next())
                    .is_some_and(|host| !host.is_empty())
        });
        self.url_label = self
            .url_label
            .map(|l| l.trim().chars().take(32).collect::<String>())
            .filter(|l| !l.is_empty());
        self
    }
}

/// Snapshot of a discovered plugin returned by `GET /api/v1/plugins`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginSnapshot {
    pub id: PluginId,
    pub label: String,
    pub slot: PluginSlot,
    pub state: PluginState,
    pub summary: Option<String>,
    pub url: Option<String>,
    pub url_label: Option<String>,
    pub can_manage: bool,
}
