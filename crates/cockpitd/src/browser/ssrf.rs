//! SSRF protection and loopback/ambiguous host validation for Web Tabs.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::str::FromStr;

use cockpit_core::WebTabUrl;

fn is_link_local_or_metadata_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_link_local() || v4 == Ipv4Addr::new(100, 100, 100, 200),
        IpAddr::V6(v6) => {
            // fe80::/10 link-local, AWS EC2 IPv6 IMDS (fd00:ec2::254), or IPv4-mapped ::ffff:169.254.0.0/16
            (v6.segments()[0] & 0xffc0) == 0xfe80
                || v6 == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254)
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|v4| v4.is_link_local() || v4 == Ipv4Addr::new(100, 100, 100, 200))
        }
    }
}

fn is_loopback_or_unspecified_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified(),
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|v4| v4.is_loopback() || v4.is_unspecified())
        }
    }
}

fn is_metadata_hostname(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    matches!(
        h.as_str(),
        "metadata.google.internal" | "metadata.goog" | "metadata" | "instance-data"
    ) || h.ends_with(".metadata.google.internal")
}

fn is_loopback_hostname(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    h.is_empty() || h == "localhost" || h.ends_with(".localhost")
}

fn is_ambiguous_numeric_ipv4(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty() || IpAddr::from_str(&h).is_ok() {
        return false;
    }
    // Reject non-canonical IPv4 encodings that Chromium normalizes (decimal `2130706433`,
    // `2852039166`, hex `0x7f000001`, octal `0177.0.0.1`, shorthand `0`, `127.1`).
    h.chars().all(|c| c.is_ascii_digit())
        || h.starts_with("0x")
        || h.split('.').all(|part| {
            !part.is_empty()
                && (part.chars().all(|c| c.is_ascii_digit())
                    || part.strip_prefix("0x").is_some_and(|hex| {
                        !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit())
                    }))
        })
}

/// Validates a Web Tab URL and unconditionally rejects link-local/metadata IPs,
/// well-known metadata hostnames, and non-canonical numeric IPv4 encodings on all ports,
/// as well as loopback addresses targeting blocked ports.
pub fn validate_web_tab_target_url(raw: &str, blocked_ports: &[u16]) -> Result<WebTabUrl, String> {
    let url = WebTabUrl::new(raw).map_err(|e| e.to_string())?;
    let s = url.as_str();
    let (default_port, rest) = if let Some(r) = s.strip_prefix("https://") {
        (443_u16, r)
    } else if let Some(r) = s.strip_prefix("http://") {
        (80_u16, r)
    } else {
        return Err("unsupported scheme".to_owned());
    };
    let authority = rest.split(['/', '?', '#', '\\']).next().unwrap_or("");
    let (host, port_opt) = parse_authority_strict(authority)?;
    let effective_port = port_opt.unwrap_or(default_port);

    if !host.is_ascii() || host.contains('%') {
        return Err("web tabs cannot navigate to non-ASCII or percent-encoded hosts".to_owned());
    }

    if is_ambiguous_numeric_ipv4(host) {
        return Err("web tabs cannot navigate to non-canonical numeric IPv4 hosts".to_owned());
    }
    if is_metadata_hostname(host) {
        return Err("web tabs cannot navigate to cloud metadata hostnames".to_owned());
    }

    if let Ok(ip) = IpAddr::from_str(host.trim_end_matches('.')) {
        if is_link_local_or_metadata_ip(ip) {
            return Err("web tabs cannot navigate to link-local or metadata addresses".to_owned());
        }
        if blocked_ports.contains(&effective_port) && is_loopback_or_unspecified_ip(ip) {
            return Err(format!(
                "web tabs cannot navigate to blocked loopback port ({effective_port})"
            ));
        }
        return Ok(url);
    }

    if blocked_ports.contains(&effective_port) {
        if is_loopback_hostname(host) {
            return Err(format!(
                "web tabs cannot navigate to blocked loopback port ({effective_port})"
            ));
        }
        if let Ok(addrs) = (host, effective_port).to_socket_addrs() {
            for addr in addrs {
                let ip = addr.ip();
                if is_loopback_or_unspecified_ip(ip) || is_link_local_or_metadata_ip(ip) {
                    return Err(format!(
                        "web tabs cannot navigate to DNS-resolved loopback/link-local port ({effective_port})"
                    ));
                }
            }
        }
    } else if let Ok(addrs) = (host, effective_port).to_socket_addrs() {
        for addr in addrs {
            if is_link_local_or_metadata_ip(addr.ip()) {
                return Err(
                    "web tabs cannot navigate to DNS-resolved link-local/metadata addresses"
                        .to_owned(),
                );
            }
        }
    }
    Ok(url)
}

fn parse_authority_strict(authority: &str) -> Result<(&str, Option<u16>), String> {
    if let Some(rest) = authority.strip_prefix('[') {
        let Some((ipv6, after)) = rest.split_once(']') else {
            return Err("invalid IPv6 authority".to_owned());
        };
        if after.is_empty() {
            return Ok((ipv6, None));
        }
        let Some(port_str) = after.strip_prefix(':') else {
            return Err("invalid IPv6 authority suffix".to_owned());
        };
        let Ok(port) = port_str.parse::<u16>() else {
            return Err("invalid authority port".to_owned());
        };
        if !port_str.bytes().all(|b| b.is_ascii_digit()) {
            return Err("invalid authority port".to_owned());
        }
        return Ok((ipv6, Some(port)));
    }
    if let Some((host, port_str)) = authority.rsplit_once(':') {
        let Ok(port) = port_str.parse::<u16>() else {
            return Err("invalid authority port".to_owned());
        };
        if !port_str.bytes().all(|b| b.is_ascii_digit()) {
            return Err("invalid authority port".to_owned());
        }
        return Ok((host, Some(port)));
    }
    Ok((authority, None))
}

#[cfg(test)]
pub(super) fn parse_authority_host_port(authority: &str) -> (&str, Option<u16>) {
    if let Some(rest) = authority.strip_prefix('[') {
        if let Some((ipv6, after)) = rest.split_once(']') {
            let port = after.strip_prefix(':').and_then(|p| p.parse::<u16>().ok());
            return (ipv6, port);
        }
        return (authority, None);
    }
    if let Some((host, port_str)) = authority.rsplit_once(':') {
        if let Ok(port) = port_str.parse::<u16>() {
            return (host, Some(port));
        }
    }
    (authority, None)
}
