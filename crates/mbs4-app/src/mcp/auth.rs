use std::{
    net::{IpAddr, SocketAddr},
    str::FromStr,
    sync::Arc,
};

use axum::{
    extract::{ConnectInfo, Request, State},
    middleware::Next,
    response::{IntoResponse, Response},
};
use headers::{authorization::Bearer, Authorization, HeaderMapExt as _};
use http::{header::WWW_AUTHENTICATE, HeaderMap, StatusCode};
use ipnet::IpNet;
use mbs4_auth::mcp::McpTokenManager;
use tracing::{info, warn};

/// Comma-separated IP addresses and CIDR ranges.
#[derive(Debug, Clone, Default)]
pub struct IpRanges(Vec<IpNet>);

impl IpRanges {
    fn contains(&self, ip: IpAddr) -> bool {
        self.0.iter().any(|range| range.contains(&ip))
    }
}

impl FromStr for IpRanges {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(|part| {
                part.parse::<IpNet>()
                    .or_else(|_| part.parse::<IpAddr>().map(IpNet::from))
                    .map_err(|_| format!("invalid IP address or range: {part}"))
            })
            .collect::<Result<_, _>>()
            .map(Self)
    }
}

#[derive(Debug, Clone, Default)]
pub struct IpFilter {
    /// Empty means all addresses
    pub allowed: IpRanges,
    pub trusted_proxies: IpRanges,
}

impl IpFilter {
    /// Only the last entry of `X-Forwarded-For` was added by our proxy, the client can forge the others.
    fn client_ip(&self, headers: &HeaderMap, peer: IpAddr) -> Option<IpAddr> {
        // IPv4 clients of an IPv6 socket have mapped addresses (::ffff:a.b.c.d)
        let peer = peer.to_canonical();
        if !self.trusted_proxies.contains(peer) {
            return Some(peer);
        }
        let Some(forwarded) = headers.get_all("x-forwarded-for").iter().next_back() else {
            return Some(peer);
        };
        let last = forwarded.to_str().ok()?.rsplit(',').next()?;
        last.trim()
            .parse::<IpAddr>()
            .ok()
            .map(|ip| ip.to_canonical())
    }

    fn is_allowed(&self, headers: &HeaderMap, peer: IpAddr) -> bool {
        self.allowed.0.is_empty()
            || self
                .client_ip(headers, peer)
                .is_some_and(|ip| self.allowed.contains(ip))
    }
}

pub(super) async fn check_client_ip(
    State(filter): State<Arc<IpFilter>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    if !filter.is_allowed(request.headers(), peer.ip()) {
        let client_ip = filter.client_ip(request.headers(), peer.ip());
        warn!("MCP request refused for client {client_ip:?} connected from {peer}");
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(request).await
}

pub(super) async fn check_token(
    State(tokens): State<Arc<McpTokenManager>>,
    request: Request,
    next: Next,
) -> Response {
    let unauthorized =
        || (StatusCode::UNAUTHORIZED, [(WWW_AUTHENTICATE, "Bearer")]).into_response();
    let Some(Authorization(bearer)) = request.headers().typed_get::<Authorization<Bearer>>() else {
        return unauthorized();
    };
    match tokens.validate(bearer.token()) {
        Ok(claim) => {
            info!("MCP request with token {:?}", claim.label);
            next.run(request).await
        }
        Err(e) => {
            warn!("Invalid MCP token: {e}");
            unauthorized()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAN: &str = "192.168.1.0/24, 2001:db8::/32";
    const PROXIES: &str = "172.16.0.0/12, ::1";

    fn is_allowed(allowed: &str, peer: &str, forwarded: &[&str]) -> bool {
        let filter = IpFilter {
            allowed: allowed.parse().unwrap(),
            trusted_proxies: PROXIES.parse().unwrap(),
        };
        let mut headers = HeaderMap::new();
        for value in forwarded {
            headers.append("x-forwarded-for", value.parse().unwrap());
        }
        filter.is_allowed(&headers, peer.parse().unwrap())
    }

    #[test]
    fn test_parse_ip_ranges() {
        let ranges: IpRanges = "10.0.0.0/8, 192.168.1.5,".parse().unwrap();
        assert!(ranges.contains("10.1.2.3".parse().unwrap()));
        assert!(ranges.contains("192.168.1.5".parse().unwrap()));
        assert!(!ranges.contains("192.168.1.6".parse().unwrap()));
        assert!("".parse::<IpRanges>().unwrap().0.is_empty());
        assert!("10.0.0.0/8,notebook".parse::<IpRanges>().is_err());
        assert!("10.0.0.0/33".parse::<IpRanges>().is_err());
    }

    #[test]
    fn test_no_ranges_allow_all_clients() {
        assert!(is_allowed("", "8.8.8.8", &[]));
        assert!(is_allowed("", "172.17.0.2", &["garbage"]));
    }

    #[test]
    fn test_client_behind_trusted_proxy() {
        assert!(is_allowed(LAN, "172.17.0.2", &["192.168.1.5"]));
        assert!(is_allowed(LAN, "::1", &["2001:db8::1"]));
        assert!(is_allowed(LAN, "::ffff:172.17.0.2", &["192.168.1.5"]));
        assert!(!is_allowed(LAN, "172.17.0.2", &["8.8.8.8"]));
        assert!(!is_allowed(LAN, "172.17.0.2", &["garbage"]));
    }

    #[test]
    fn test_forged_forwarded_entries_are_ignored() {
        assert!(!is_allowed(LAN, "172.17.0.2", &["192.168.1.5, 8.8.8.8"]));
        assert!(!is_allowed(LAN, "172.17.0.2", &["192.168.1.5", "8.8.8.8"]));
        assert!(is_allowed(LAN, "172.17.0.2", &["8.8.8.8, 192.168.1.5"]));
    }

    #[test]
    fn test_forwarded_header_of_untrusted_peer_is_ignored() {
        assert!(!is_allowed(LAN, "8.8.8.8", &["192.168.1.5"]));
        assert!(is_allowed(LAN, "192.168.1.5", &["8.8.8.8"]));
    }

    #[test]
    fn test_direct_connection_uses_peer_address() {
        assert!(is_allowed(LAN, "192.168.1.5", &[]));
        assert!(is_allowed(LAN, "::ffff:192.168.1.5", &[]));
        assert!(!is_allowed(LAN, "8.8.8.8", &[]));
        assert!(!is_allowed(LAN, "172.17.0.2", &[]));
        assert!(is_allowed("172.17.0.2", "172.17.0.2", &[]));
    }
}
