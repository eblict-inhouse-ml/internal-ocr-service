//! Client address resolution and CIDR allowlists (machine-client-auth spec
//! "Per-client IP allowlist").
//!
//! `X-Forwarded-For` is honored only when the immediate peer is a configured
//! trusted proxy; otherwise it is ignored, so an outside caller cannot claim
//! an allowed address.

use std::net::IpAddr;

use axum::http::HeaderMap;
use ipnetwork::IpNetwork;

fn contains(nets: &[IpNetwork], ip: IpAddr) -> bool {
    nets.iter().any(|n| n.contains(ip))
}

/// The caller's address. With a trusted peer, the right-most `X-Forwarded-For`
/// entry that is not itself a trusted proxy (so entries a client prepended
/// cannot win); otherwise the peer.
pub fn resolve(peer: IpAddr, headers: &HeaderMap, trusted: &[IpNetwork]) -> IpAddr {
    if !contains(trusted, peer) {
        return peer;
    }
    let forwarded = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let hops: Vec<&str> = forwarded.collect();
    for hop in hops.iter().rev() {
        match hop.parse::<IpAddr>() {
            Ok(ip) if contains(trusted, ip) => {}
            Ok(ip) => return ip,
            // An unparsable hop cannot be trusted: stop at the peer.
            Err(_) => return peer,
        }
    }
    peer
}

/// An empty allowlist allows every address.
pub fn allowed(allowlist: &[IpNetwork], ip: IpAddr) -> bool {
    allowlist.is_empty() || contains(allowlist, ip)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nets(list: &[&str]) -> Vec<IpNetwork> {
        list.iter().map(|s| s.parse().unwrap()).collect()
    }

    fn xff(v: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", v.parse().unwrap());
        h
    }

    #[test]
    fn untrusted_peer_header_is_ignored() {
        let peer: IpAddr = "203.0.113.7".parse().unwrap();
        assert_eq!(
            resolve(peer, &xff("10.20.1.5"), &nets(&["172.20.151.0/27"])),
            peer
        );
        assert_eq!(resolve(peer, &xff("10.20.1.5"), &[]), peer);
    }

    #[test]
    fn trusted_peer_header_is_used() {
        let proxy: IpAddr = "172.20.151.2".parse().unwrap();
        let t = nets(&["172.20.151.0/27"]);
        assert_eq!(
            resolve(proxy, &xff("10.20.1.5"), &t),
            "10.20.1.5".parse::<IpAddr>().unwrap()
        );
        // A client-supplied entry before the proxy-appended one does not win.
        assert_eq!(
            resolve(proxy, &xff("10.99.9.9, 203.0.113.7"), &t),
            "203.0.113.7".parse::<IpAddr>().unwrap()
        );
        // Trusted hops are skipped.
        assert_eq!(
            resolve(proxy, &xff("203.0.113.7, 172.20.151.5"), &t),
            "203.0.113.7".parse::<IpAddr>().unwrap()
        );
        assert_eq!(resolve(proxy, &HeaderMap::new(), &t), proxy);
        assert_eq!(resolve(proxy, &xff("garbage"), &t), proxy);
    }

    #[test]
    fn allowlist() {
        let list = nets(&["10.20.0.0/16", "2001:db8::/32"]);
        assert!(allowed(&list, "10.20.1.5".parse().unwrap()));
        assert!(allowed(&list, "2001:db8::1".parse().unwrap()));
        assert!(!allowed(&list, "203.0.113.7".parse().unwrap()));
        assert!(allowed(&[], "203.0.113.7".parse().unwrap()));
    }
}
