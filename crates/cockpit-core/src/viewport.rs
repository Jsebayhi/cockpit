//! Terminal viewport geometry and single-writer resize lease.

use serde::{Deserialize, Serialize};

use crate::{ClientId, DomainError};

#[derive(Deserialize)]
struct RawViewportGeometry {
    cols: u16,
    rows: u16,
}

/// Validated non-zero terminal dimensions (enforced on construction and deserialization).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawViewportGeometry")]
pub struct ViewportGeometry {
    cols: u16,
    rows: u16,
}

impl TryFrom<RawViewportGeometry> for ViewportGeometry {
    type Error = DomainError;

    fn try_from(raw: RawViewportGeometry) -> Result<Self, Self::Error> {
        Self::new(raw.cols, raw.rows)
    }
}

impl ViewportGeometry {
    pub fn new(cols: u16, rows: u16) -> Result<Self, DomainError> {
        if cols == 0 || rows == 0 {
            return Err(DomainError::InvalidGeometry { cols, rows });
        }
        Ok(Self { cols, rows })
    }

    #[must_use]
    pub const fn cols(self) -> u16 {
        self.cols
    }

    #[must_use]
    pub const fn rows(self) -> u16 {
        self.rows
    }
}

/// Single-writer viewport resize lease preventing desktop/mobile SIGWINCH wars.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewportLease {
    holder: Option<ClientId>,
    geometry: ViewportGeometry,
}

impl ViewportLease {
    #[must_use]
    pub const fn new(initial: ViewportGeometry) -> Self {
        Self {
            holder: None,
            geometry: initial,
        }
    }

    #[must_use]
    pub const fn holder(&self) -> Option<ClientId> {
        self.holder
    }

    #[must_use]
    pub const fn geometry(&self) -> ViewportGeometry {
        self.geometry
    }

    /// Explicitly transfers the single-writer resize lease to `client`.
    pub fn claim(&mut self, client: ClientId) {
        self.holder = Some(client);
    }

    /// Releases the lease if held by `client`.
    pub fn release(&mut self, client: ClientId) {
        if self.holder == Some(client) {
            self.holder = None;
        }
    }

    /// Applies a resize strictly if `client` holds the active lease.
    pub fn authorize_resize(
        &mut self,
        client: ClientId,
        geometry: ViewportGeometry,
    ) -> Result<ViewportGeometry, DomainError> {
        if self.holder != Some(client) {
            return Err(DomainError::ViewportLeaseDenied { client });
        }
        self.geometry = geometry;
        Ok(geometry)
    }
}
