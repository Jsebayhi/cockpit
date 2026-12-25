//! Exhaustive coverage & mutant-killing test suite for `cockpit-ingress`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

use cockpit_ingress::{IngressError, IngressMode, MacAddress, PrivateLanIp, UnprivilegedPort};

#[test]
fn ingress_exhaustive_ip_mac_port_and_serde_roundtrips() -> Result<(), Box<dyn std::error::Error>> {
    let p = UnprivilegedPort::new(1024)?;
    assert_eq!(p.get(), 1024);

    // IPv4-mapped IPv6 private accepted; mapped public & mapped unspecified rejected; global IPv6 rejected.
    let mapped_priv = PrivateLanIp::from_str("::ffff:192.168.1.42")?;
    assert!(matches!(mapped_priv.get(), IpAddr::V6(_)));
    assert!(PrivateLanIp::from_str("::ffff:8.8.8.8").is_err());
    assert!(PrivateLanIp::from_str("2001:db8::1").is_err());
    assert_eq!(
        PrivateLanIp::new(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        Err(IngressError::NonPrivateLanIp(IpAddr::V4(
            Ipv4Addr::LOCALHOST
        )))
    );
    assert_eq!(
        PrivateLanIp::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED)),
        Err(IngressError::WildcardBindForbidden(IpAddr::V6(
            Ipv6Addr::UNSPECIFIED
        )))
    );

    // MAC address accessors, Display, and extra-octet / wrong-len rejections.
    let mac = MacAddress::from_str("aa:bb:cc:dd:ee:01")?;
    assert_eq!(mac.octets(), [0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0x01]);
    assert_eq!(mac.to_string(), "aa:bb:cc:dd:ee:01");
    assert!(MacAddress::from_str("aa:bb:cc:dd:ee:01:02").is_err());
    assert!(MacAddress::from_str("a:bb:cc:dd:ee:01").is_err());

    // Serde roundtrips for both IngressMode variants.
    let loopback = IngressMode::loopback(7000, 7001)?;
    let loopback_json = serde_json::to_string(&loopback)?;
    assert_eq!(
        serde_json::from_str::<IngressMode>(&loopback_json)?,
        loopback
    );

    let lan = IngressMode::home_lan_tls("10.0.0.5", 7443, 7444, "aa:bb:cc:dd:ee:01")?;
    let lan_json = serde_json::to_string(&lan)?;
    assert_eq!(serde_json::from_str::<IngressMode>(&lan_json)?, lan);

    Ok(())
}

#[test]
fn ingress_enforces_private_ip_mac_ports_and_deserialize_invariants(
) -> Result<(), Box<dyn std::error::Error>> {
    // Valid LoopbackOnly.
    assert!(IngressMode::loopback(8766, 8767).is_ok());

    // Port collisions rejected in both modes.
    assert_eq!(
        IngressMode::loopback(8766, 8766),
        Err(IngressError::PreviewOriginCollision(8766))
    );
    assert_eq!(
        IngressMode::home_lan_tls("192.168.1.50", 7443, 7443, "aa:bb:cc:dd:ee:ff"),
        Err(IngressError::PreviewOriginCollision(7443))
    );

    // Privileged / zero ports rejected.
    assert_eq!(
        IngressMode::loopback(0, 8767),
        Err(IngressError::PrivilegedPort(0))
    );
    assert_eq!(
        IngressMode::loopback(80, 8767),
        Err(IngressError::PrivilegedPort(80))
    );
    assert_eq!(
        IngressMode::loopback(1023, 8767),
        Err(IngressError::PrivilegedPort(1023))
    );

    // Unspecified, padded, invalid, loopback, and public IPs rejected for HomeLanTls.
    for bad_ip in [
        "0.0.0.0",
        "::",
        "::0",
        "0:0:0:0:0:0:0:0",
        "::ffff:0.0.0.0",
        " 0.0.0.0",
        "127.0.0.1",
        "8.8.8.8",
        "not-an-ip",
    ] {
        assert!(
            IngressMode::home_lan_tls(bad_ip, 7443, 7444, "aa:bb:cc:dd:ee:ff").is_err(),
            "expected HomeLanTls to reject bind_ip={bad_ip}"
        );
    }

    // Invalid, empty, zero, and broadcast MACs rejected.
    for bad_mac in [
        "",
        "00:00:00:00:00:00",
        "ff:ff:ff:ff:ff:ff",
        "aa:bb:cc",
        "zz:bb:cc:dd:ee:ff",
    ] {
        assert!(
            IngressMode::home_lan_tls("192.168.1.50", 7443, 7444, bad_mac).is_err(),
            "expected HomeLanTls to reject mac={bad_mac}"
        );
    }

    // Valid RFC 1918 IPv4 and IPv6 ULA accepted.
    assert!(IngressMode::home_lan_tls("192.168.1.50", 7443, 7444, "aa:bb:cc:dd:ee:ff").is_ok());
    assert!(
        IngressMode::home_lan_tls("fd12:3456:789a::1", 7443, 7444, "aa:bb:cc:dd:ee:ff").is_ok()
    );

    // Deserialization must enforce all invariants too.
    let bad_serde = r#"{"mode":"home_lan_tls","bind_ip":"8.8.8.8","control_port":7443,"preview_port":7443,"pinned_gateway_mac":""}"#;
    let parsed: Result<IngressMode, _> = serde_json::from_str(bad_serde);
    assert!(parsed.is_err());
    Ok(())
}
