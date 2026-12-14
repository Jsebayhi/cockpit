//! Default-deny network ingress configuration and physical preview-origin boundaries.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors enforcing ingress security invariants.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IngressError {
    #[error("control plane port ({0}) and preview origin port must be distinct")]
    PreviewOriginCollision(u16),

    #[error("port {0} is privileged or zero; port must be >= 1024")]
    PrivilegedPort(u16),

    #[error("bind IP '{0}' is not a valid IP address")]
    InvalidIpAddress(String),

    #[error("wildcard/unspecified bind IP '{0}' is forbidden")]
    WildcardBindForbidden(IpAddr),

    #[error("bind IP '{0}' is not a private LAN address (RFC 1918 / ULA)")]
    NonPrivateLanIp(IpAddr),

    #[error("invalid MAC address '{0}' (expected 6 colon-separated hex octets, non-zero, non-broadcast)")]
    InvalidMacAddress(String),
}

/// Validated non-privileged TCP port (`>= 1024`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "u16")]
pub struct UnprivilegedPort(u16);

impl UnprivilegedPort {
    pub fn new(port: u16) -> Result<Self, IngressError> {
        if port < 1024 {
            return Err(IngressError::PrivilegedPort(port));
        }
        Ok(Self(port))
    }

    #[must_use]
    pub const fn get(self) -> u16 {
        self.0
    }
}

impl TryFrom<u16> for UnprivilegedPort {
    type Error = IngressError;

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

/// Validated private LAN IP address (RFC 1918 IPv4 or IPv6 ULA `fc00::/7`).
///
/// Mechanically rejects `0.0.0.0`, `::`, IPv4-mapped unspecified `::ffff:0.0.0.0`,
/// loopback, multicast, and public routable IPs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PrivateLanIp(IpAddr);

impl PrivateLanIp {
    pub fn new(ip: IpAddr) -> Result<Self, IngressError> {
        match ip {
            IpAddr::V4(v4) => {
                if v4.is_unspecified() {
                    return Err(IngressError::WildcardBindForbidden(ip));
                }
                if !is_rfc1918(v4) {
                    return Err(IngressError::NonPrivateLanIp(ip));
                }
                Ok(Self(ip))
            }
            IpAddr::V6(v6) => {
                if v6.is_unspecified() {
                    return Err(IngressError::WildcardBindForbidden(ip));
                }
                if let Some(mapped_v4) = v6.to_ipv4_mapped() {
                    if mapped_v4.is_unspecified() {
                        return Err(IngressError::WildcardBindForbidden(ip));
                    }
                    if !is_rfc1918(mapped_v4) {
                        return Err(IngressError::NonPrivateLanIp(ip));
                    }
                    return Ok(Self(ip));
                }
                if !is_ipv6_ula(v6) {
                    return Err(IngressError::NonPrivateLanIp(ip));
                }
                Ok(Self(ip))
            }
        }
    }

    #[must_use]
    pub const fn get(self) -> IpAddr {
        self.0
    }
}

const fn is_rfc1918(ip: Ipv4Addr) -> bool {
    ip.is_private()
}

const fn is_ipv6_ula(ip: Ipv6Addr) -> bool {
    let [first, ..] = ip.segments();
    (first & 0xfe00) == 0xfc00
}

impl FromStr for PrivateLanIp {
    type Err = IngressError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let ip = IpAddr::from_str(s).map_err(|_| IngressError::InvalidIpAddress(s.to_owned()))?;
        Self::new(ip)
    }
}

impl TryFrom<String> for PrivateLanIp {
    type Error = IngressError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::from_str(&value)
    }
}

impl From<PrivateLanIp> for String {
    fn from(ip: PrivateLanIp) -> Self {
        ip.0.to_string()
    }
}

/// Validated 6-octet IEEE 802 MAC address (rejects empty, malformed, zero, and broadcast).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct MacAddress([u8; 6]);

impl MacAddress {
    #[must_use]
    pub const fn octets(self) -> [u8; 6] {
        self.0
    }
}

impl FromStr for MacAddress {
    type Err = IngressError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut octets = [0_u8; 6];
        let mut count: usize = 0;

        for part in s.split(':') {
            if part.len() != 2 {
                return Err(IngressError::InvalidMacAddress(s.to_owned()));
            }
            let byte = u8::from_str_radix(part, 16)
                .map_err(|_| IngressError::InvalidMacAddress(s.to_owned()))?;
            let Some(slot) = octets.get_mut(count) else {
                return Err(IngressError::InvalidMacAddress(s.to_owned()));
            };
            *slot = byte;
            count = count
                .checked_add(1)
                .ok_or_else(|| IngressError::InvalidMacAddress(s.to_owned()))?;
        }

        if count != 6 || octets == [0_u8; 6] || octets == [0xff_u8; 6] {
            return Err(IngressError::InvalidMacAddress(s.to_owned()));
        }

        Ok(Self(octets))
    }
}

impl TryFrom<String> for MacAddress {
    type Error = IngressError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::from_str(&value)
    }
}

impl fmt::Display for MacAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b, c, d, e, g] = self.0;
        write!(f, "{a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}:{g:02x}")
    }
}

impl From<MacAddress> for String {
    fn from(mac: MacAddress) -> Self {
        mac.to_string()
    }
}

#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
enum RawIngressMode {
    LoopbackOnly {
        control_port: UnprivilegedPort,
        preview_port: UnprivilegedPort,
    },
    HomeLanTls {
        bind_ip: PrivateLanIp,
        control_port: UnprivilegedPort,
        preview_port: UnprivilegedPort,
        pinned_gateway_mac: MacAddress,
    },
}

/// Supported ingress postures (zero embedded VPN code; invariants enforced on construction & serde).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", try_from = "RawIngressMode")]
pub enum IngressMode {
    /// Default posture: binds strictly to loopback (`127.0.0.1`).
    LoopbackOnly {
        control_port: UnprivilegedPort,
        preview_port: UnprivilegedPort,
    },
    /// Opt-in Home LAN HTTPS pinned to a verified Home Router gateway MAC.
    HomeLanTls {
        bind_ip: PrivateLanIp,
        control_port: UnprivilegedPort,
        preview_port: UnprivilegedPort,
        pinned_gateway_mac: MacAddress,
    },
}

impl TryFrom<RawIngressMode> for IngressMode {
    type Error = IngressError;

    fn try_from(raw: RawIngressMode) -> Result<Self, Self::Error> {
        let mode = match raw {
            RawIngressMode::LoopbackOnly {
                control_port,
                preview_port,
            } => Self::LoopbackOnly {
                control_port,
                preview_port,
            },
            RawIngressMode::HomeLanTls {
                bind_ip,
                control_port,
                preview_port,
                pinned_gateway_mac,
            } => Self::HomeLanTls {
                bind_ip,
                control_port,
                preview_port,
                pinned_gateway_mac,
            },
        };
        mode.validate()?;
        Ok(mode)
    }
}

impl IngressMode {
    pub fn loopback(control_port: u16, preview_port: u16) -> Result<Self, IngressError> {
        let mode = Self::LoopbackOnly {
            control_port: UnprivilegedPort::new(control_port)?,
            preview_port: UnprivilegedPort::new(preview_port)?,
        };
        mode.validate()?;
        Ok(mode)
    }

    pub fn home_lan_tls(
        bind_ip: &str,
        control_port: u16,
        preview_port: u16,
        pinned_gateway_mac: &str,
    ) -> Result<Self, IngressError> {
        let mode = Self::HomeLanTls {
            bind_ip: PrivateLanIp::from_str(bind_ip)?,
            control_port: UnprivilegedPort::new(control_port)?,
            preview_port: UnprivilegedPort::new(preview_port)?,
            pinned_gateway_mac: MacAddress::from_str(pinned_gateway_mac)?,
        };
        mode.validate()?;
        Ok(mode)
    }

    /// Validates cross-field security invariants (physical preview-origin separation).
    pub fn validate(&self) -> Result<(), IngressError> {
        let (control, preview) = match self {
            Self::LoopbackOnly {
                control_port,
                preview_port,
            }
            | Self::HomeLanTls {
                control_port,
                preview_port,
                ..
            } => (*control_port, *preview_port),
        };
        if control == preview {
            return Err(IngressError::PreviewOriginCollision(control.get()));
        }
        Ok(())
    }
}
