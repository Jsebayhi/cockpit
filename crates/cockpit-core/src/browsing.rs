//! Isolated host browsing context metadata.

use serde::{Deserialize, Serialize};

use crate::{BrowsingContextId, DomainError};

#[derive(Deserialize)]
struct RawBrowsingContext {
    id: BrowsingContextId,
    name: String,
    #[serde(default)]
    color: Option<String>,
}

/// Persisted metadata for an isolated host Browsing Context (cookie/login profile).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawBrowsingContext")]
pub struct BrowsingContext {
    pub id: BrowsingContextId,
    pub name: String,
    #[serde(default)]
    pub color: Option<String>,
}

impl TryFrom<RawBrowsingContext> for BrowsingContext {
    type Error = DomainError;

    fn try_from(raw: RawBrowsingContext) -> Result<Self, Self::Error> {
        Self::new(raw.id, raw.name, raw.color)
    }
}

impl BrowsingContext {
    pub fn new(
        id: BrowsingContextId,
        name: impl Into<String>,
        color: Option<String>,
    ) -> Result<Self, DomainError> {
        let trimmed: String = name.into().trim().chars().take(64).collect();
        if trimmed.is_empty() {
            return Err(DomainError::EmptyBrowsingContextName);
        }
        let clean_color = color.map(|c| c.trim().to_owned()).filter(|c| {
            c.len() == 7 && c.starts_with('#') && c.bytes().skip(1).all(|b| b.is_ascii_hexdigit())
        });
        Ok(Self {
            id,
            name: trimmed,
            color: clean_color,
        })
    }
}
