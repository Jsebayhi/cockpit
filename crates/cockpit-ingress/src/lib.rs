//! Default-deny network ingress configuration and physical preview-origin boundaries.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Supported ingress postures (zero embedded VPN code).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum IngressMode {
    /// Default posture: binds strictly to loopback (`127.0.0.1`).
    LoopbackOnly {
        control_port: u16,
        preview_port: u16,
    },
    /// Opt-in Home LAN HTTPS pinned to a verified Home Router gateway MAC.
    HomeLanTls {
        bind_ip: String,
        control_port: u16,
        preview_port: u16,
        pinned_gateway_mac: String,
    },
}

/// Errors enforcing ingress security invariants.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IngressError {
    #[error("control plane port ({0}) and preview origin port must be distinct")]
    PreviewOriginCollision(u16),

    #[error("wildcard 0.0.0.0 binding is forbidden; bind a specific interface IP")]
    WildcardBindForbidden,
}

impl IngressMode {
    /// Validates security invariants (physical preview-origin separation and zero `0.0.0.0`).
    pub fn validate(&self) -> Result<(), IngressError> {
        match self {
            Self::LoopbackOnly {
                control_port,
                preview_port,
            } => {
                if control_port == preview_port {
                    return Err(IngressError::PreviewOriginCollision(*control_port));
                }
                Ok(())
            }
            Self::HomeLanTls {
                bind_ip,
                control_port,
                preview_port,
                ..
            } => {
                if bind_ip == "0.0.0.0" || bind_ip == "::" {
                    return Err(IngressError::WildcardBindForbidden);
                }
                if control_port == preview_port {
                    return Err(IngressError::PreviewOriginCollision(*control_port));
                }
                Ok(())
            }
        }
    }
}
