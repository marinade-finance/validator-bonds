//! Per-IP rate limiting via `tower_governor`.
//!
//! # Trust model
//!
//! Client IP is read from `cf-connecting-ip` (trusted when present) and
//! falls back to the peer socket address (axum `ConnectInfo`). This is safe
//! *only* under the invariant that the origin is reachable exclusively through
//! Cloudflare, enforced at the infrastructure layer (security group / WAF /
//! network ACL). If that invariant ever breaks, a client reaching the origin
//! directly can spoof `cf-connecting-ip` to a fresh value per request and
//! obtain a brand-new bucket each time, effectively bypassing the limiter.
//! This is an **accepted risk**: we rely on the network layer.
//!
//! Generic forwarding headers (`x-forwarded-for`, `x-real-ip`) are
//! intentionally NOT consulted — they are spoofable and not what Cloudflare
//! sends. This is why we use a custom [`CfConnectingIpKeyExtractor`] rather
//! than `tower_governor`'s `SmartIpKeyExtractor` (which would trust them).

use std::net::{IpAddr, Ipv6Addr, SocketAddr};

use axum::extract::ConnectInfo;
use axum::http::Request;
use tower_governor::key_extractor::KeyExtractor;
use tower_governor::GovernorError;

/// Per-client rate-limit key: `cf-connecting-ip` when present and parseable, otherwise the peer
/// socket IP; an IPv6 address counts as its /64. See the module-level trust model.
#[derive(Clone, Debug)]
pub struct CfConnectingIpKeyExtractor;

impl KeyExtractor for CfConnectingIpKeyExtractor {
    type Key = IpAddr;

    fn extract<T>(&self, req: &Request<T>) -> Result<Self::Key, GovernorError> {
        let cf = req
            .headers()
            .get("cf-connecting-ip")
            .and_then(|v| v.to_str().ok());
        let peer = req
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ci| ci.0);
        pick_client_ip(cf, peer)
            .map(rate_limit_key)
            .ok_or(GovernorError::UnableToExtractKey)
    }
}

/// One subscriber usually holds a whole IPv6 /64, so per-address keys would hand it 2^64 buckets.
fn rate_limit_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(Ipv6Addr::from(u128::from(v6) & (u128::MAX << 64))),
        },
    }
}

/// IP resolution: a valid `cf-connecting-ip` wins; otherwise the peer IP.
fn pick_client_ip(cf: Option<&str>, remote: Option<SocketAddr>) -> Option<IpAddr> {
    if let Some(s) = cf {
        if let Ok(ip) = s.parse() {
            return Some(ip);
        }
    }
    remote.map(|s| s.ip())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    fn sock(ip: &str) -> SocketAddr {
        SocketAddr::new(ip.parse().unwrap(), 1234)
    }

    #[test]
    fn cf_connecting_ip_is_used_when_valid() {
        assert_eq!(
            pick_client_ip(Some("1.2.3.4"), Some(sock("9.9.9.9"))),
            Some(IpAddr::V4(Ipv4Addr::new(1, 2, 3, 4))),
            "valid cf-connecting-ip must win over the peer address",
        );
    }

    #[test]
    fn cf_connecting_ip_supports_ipv6() {
        assert_eq!(
            pick_client_ip(Some("::1"), None),
            Some(IpAddr::V6(Ipv6Addr::LOCALHOST)),
        );
    }

    #[test]
    fn falls_back_to_peer_when_cf_missing_or_unparseable() {
        let peer = Some(sock("9.9.9.9"));
        assert_eq!(
            pick_client_ip(None, peer),
            Some(IpAddr::V4(Ipv4Addr::new(9, 9, 9, 9))),
            "no cf header → peer ip",
        );
        assert_eq!(
            pick_client_ip(Some("not-an-ip"), peer),
            Some(IpAddr::V4(Ipv4Addr::new(9, 9, 9, 9))),
            "garbage cf header → peer ip",
        );
    }

    #[test]
    fn returns_none_when_no_ip_available() {
        assert_eq!(pick_client_ip(None, None), None);
        assert_eq!(pick_client_ip(Some("garbage"), None), None);
    }

    // Pins current behavior: with no `cf-connecting-ip` header and no `ConnectInfo`
    // extension, the extractor errors (tower_governor renders 500) rather than
    // failing open. Unreachable in production — the server is served via
    // `into_make_service_with_connect_info`, so `ConnectInfo` is always present.
    fn key(ip: &str) -> IpAddr {
        rate_limit_key(ip.parse().unwrap())
    }

    #[test]
    fn ipv6_addresses_of_one_slash_64_share_a_key() {
        assert_eq!(
            key("2001:db8:1:2::1"),
            key("2001:db8:1:2:ffff:ffff:ffff:ffff")
        );
        assert_eq!(
            key("2001:db8:1:2:abcd::5"),
            "2001:db8:1:2::".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn ipv6_addresses_of_different_slash_64_get_different_keys() {
        assert_ne!(key("2001:db8:1:2::1"), key("2001:db8:1:3::1"));
    }

    #[test]
    fn ipv4_addresses_keep_their_own_key() {
        assert_eq!(key("1.2.3.4"), "1.2.3.4".parse::<IpAddr>().unwrap());
        assert_ne!(key("1.2.3.4"), key("1.2.3.5"));
    }

    #[test]
    fn ipv4_mapped_ipv6_uses_the_ipv4_key() {
        assert_eq!(key("::ffff:1.2.3.4"), key("1.2.3.4"));
    }

    #[test]
    fn extract_masks_the_cf_connecting_ip_header() {
        let req = axum::http::Request::builder()
            .header("cf-connecting-ip", "2001:db8:1:2:3:4:5:6")
            .body(())
            .unwrap();
        assert_eq!(
            CfConnectingIpKeyExtractor.extract(&req).unwrap(),
            "2001:db8:1:2::".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn extract_errors_when_no_ip_available() {
        let req = axum::http::Request::builder().body(()).unwrap();
        let err = CfConnectingIpKeyExtractor.extract(&req).unwrap_err();
        assert!(matches!(err, GovernorError::UnableToExtractKey));
    }
}
