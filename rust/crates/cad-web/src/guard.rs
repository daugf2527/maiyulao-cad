//! Defense-in-depth local security guard and 256-bit capability token validation.
//!
//! Enforces loopback peer address, exact bound local `Host`, `Origin` verification,
//! `Sec-Fetch-Site: same-origin`, and constant-time Bearer token (or `x-maiyulao-client: web`
//! in `dev_proxy` mode).

use cad_runtime::error_classify::CadError;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

/// Immutable security policy for incoming HTTP requests.
#[derive(Debug, Clone)]
pub struct SessionGuard {
    port: u16,
    token: String,
    dev_proxy: bool,
    dev_allowed_origins: Vec<String>,
}

/// Request metadata inspected by [`SessionGuard`].
#[derive(Debug, Clone, Copy)]
pub struct CallerMeta<'a> {
    pub peer_ip: IpAddr,
    pub host: Option<&'a str>,
    pub origin: Option<&'a str>,
    pub sec_fetch_site: Option<&'a str>,
    pub authorization: Option<&'a str>,
    pub client_header: Option<&'a str>,
}

impl SessionGuard {
    /// Construct a new guard with a freshly generated 256-bit CSPRNG capability token.
    pub fn new(
        bound_addr: SocketAddr,
        dev_proxy: bool,
        dev_allowed_origins: Vec<String>,
    ) -> Result<Self, CadError> {
        let token = generate_session_token()?;
        Ok(Self::with_token(
            bound_addr.port(),
            token,
            dev_proxy,
            dev_allowed_origins,
        ))
    }

    /// Construct a guard with an explicit token (useful for deterministic unit tests).
    pub fn with_token(
        port: u16,
        token: String,
        dev_proxy: bool,
        dev_allowed_origins: Vec<String>,
    ) -> Self {
        let normalized_origins = dev_allowed_origins
            .into_iter()
            .map(|o| o.trim().trim_end_matches('/').to_ascii_lowercase())
            .filter(|o| !o.is_empty())
            .collect();
        Self {
            port,
            token,
            dev_proxy,
            dev_allowed_origins: normalized_origins,
        }
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn dev_proxy(&self) -> bool {
        self.dev_proxy
    }

    /// Validate an `/api/*` request against all defense-in-depth security layers.
    pub fn is_api_allowed(&self, caller: CallerMeta<'_>) -> bool {
        if !self.is_asset_allowed(caller) {
            return false;
        }
        if caller.sec_fetch_site != Some("same-origin") {
            return false;
        }
        let bearer_ok = caller
            .authorization
            .and_then(|v| v.strip_prefix("Bearer "))
            .is_some_and(|presented| constant_time_eq(presented.as_bytes(), self.token.as_bytes()));

        if self.dev_proxy {
            bearer_ok || caller.client_header == Some("web")
        } else {
            bearer_ok
        }
    }

    /// Validate a static asset / HTML shell request (loopback peer + exact local Host + Origin).
    pub fn is_asset_allowed(&self, caller: CallerMeta<'_>) -> bool {
        if !is_loopback_ip(caller.peer_ip) {
            return false;
        }
        let Some(raw_host) = caller.host else {
            return false;
        };
        let host = raw_host.trim().to_ascii_lowercase();
        if !self.is_allowed_host(&host) {
            return false;
        }
        if let Some(raw_origin) = caller.origin {
            let origin = raw_origin.trim().trim_end_matches('/').to_ascii_lowercase();
            let expected = format!("http://{host}");
            if origin != expected && !(self.dev_proxy && self.is_allowed_dev_origin(&origin)) {
                return false;
            }
        }
        true
    }

    fn is_allowed_host(&self, host_lower: &str) -> bool {
        let port = self.port;
        if host_lower == format!("127.0.0.1:{port}")
            || host_lower == format!("localhost:{port}")
            || host_lower == format!("[::1]:{port}")
        {
            return true;
        }
        if self.dev_proxy {
            return self.dev_allowed_origins.iter().any(|origin| {
                origin
                    .strip_prefix("http://")
                    .is_some_and(|dev_host| dev_host == host_lower)
            });
        }
        false
    }

    fn is_allowed_dev_origin(&self, origin_lower: &str) -> bool {
        self.dev_allowed_origins.iter().any(|o| o == origin_lower)
    }
}

/// Generate a 256-bit cryptographically random capability token encoded as 64 lowercase hex chars.
pub fn generate_session_token() -> Result<String, CadError> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|err| CadError::runtime(format!("ServerError: failed to generate session token: {err}")))?;
    let mut hex = String::with_capacity(64);
    for b in bytes {
        hex.push(HEX[usize::from(b >> 4)] as char);
        hex.push(HEX[usize::from(b & 0x0f)] as char);
    }
    Ok(hex)
}

/// Constant-time slice equality avoiding early-exit timing side channels.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

/// Return true if `ip` is IPv4 loopback, IPv6 loopback, or IPv4-mapped IPv6 loopback (`::ffff:127.x`).
pub fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            if v6.is_loopback() {
                return true;
            }
            match v6.octets() {
                [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, a, b, c, d] => {
                    Ipv4Addr::new(a, b, c, d).is_loopback()
                }
                _ => false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv6Addr;

    fn test_guard(dev_proxy: bool) -> SessionGuard {
        SessionGuard::with_token(
            8787,
            "a".repeat(64),
            dev_proxy,
            vec![
                "http://localhost:5173".to_string(),
                "http://127.0.0.1:5173".to_string(),
            ],
        )
    }

    #[test]
    fn generates_unique_256_bit_hex_tokens() {
        let t1 = generate_session_token().unwrap();
        let t2 = generate_session_token().unwrap();
        assert_eq!(t1.len(), 64);
        assert_eq!(t2.len(), 64);
        assert_ne!(t1, t2);
        assert!(t1.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn constant_time_eq_checks_exact_bytes() {
        assert!(constant_time_eq(b"secret", b"secret"));
        assert!(!constant_time_eq(b"secret", b"secreu"));
        assert!(!constant_time_eq(b"secret", b"short"));
    }

    #[test]
    fn accepts_valid_local_requests_and_rejects_rebinding_and_foreign_origins() {
        let guard = test_guard(false);
        let auth = format!("Bearer {}", guard.token());
        let valid = CallerMeta {
            peer_ip: IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
            host: Some("127.0.0.1:8787"),
            origin: Some("http://127.0.0.1:8787"),
            sec_fetch_site: Some("same-origin"),
            authorization: Some(&auth),
            client_header: None,
        };
        assert!(guard.is_api_allowed(valid));

        // IPv6 loopback and IPv4-mapped IPv6 loopback
        let v6_mapped = Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0x7f00, 0x0001);
        assert!(guard.is_api_allowed(CallerMeta {
            peer_ip: IpAddr::V6(v6_mapped),
            host: Some("localhost:8787"),
            origin: None,
            ..valid
        }));
        assert!(guard.is_api_allowed(CallerMeta {
            peer_ip: IpAddr::V6(Ipv6Addr::LOCALHOST),
            host: Some("[::1]:8787"),
            origin: Some("http://[::1]:8787"),
            ..valid
        }));

        // Rejects non-loopback peer IPs
        for bad_ip in [
            "192.168.1.20".parse().unwrap(),
            "::ffff:192.168.1.20".parse().unwrap(),
            "fe80::1".parse().unwrap(),
            "10.127.0.1".parse().unwrap(),
        ] {
            assert!(!guard.is_api_allowed(CallerMeta { peer_ip: bad_ip, ..valid }));
        }

        // Rejects DNS rebinding hosts, wrong port, wrong origin, wrong Sec-Fetch-Site, bad token
        for bad_host in ["evil.example:8787", "localhost.evil.example:8787", "localhost:3000", "localhost"] {
            assert!(!guard.is_api_allowed(CallerMeta { host: Some(bad_host), origin: None, ..valid }));
        }
        assert!(!guard.is_api_allowed(CallerMeta { host: None, origin: None, ..valid }));
        assert!(!guard.is_api_allowed(CallerMeta { origin: Some("https://evil.example"), ..valid }));
        assert!(!guard.is_api_allowed(CallerMeta { origin: Some("http://localhost:5173"), ..valid }));
        assert!(!guard.is_api_allowed(CallerMeta { origin: Some("null"), ..valid }));
        for bad_site in ["cross-site", "same-site", "none", ""] {
            assert!(!guard.is_api_allowed(CallerMeta { sec_fetch_site: Some(bad_site), ..valid }));
        }
        assert!(!guard.is_api_allowed(CallerMeta { sec_fetch_site: None, ..valid }));
        assert!(!guard.is_api_allowed(CallerMeta { authorization: None, client_header: Some("web"), ..valid }));
        let wrong_auth = format!("Bearer {}", "b".repeat(64));
        assert!(!guard.is_api_allowed(CallerMeta { authorization: Some(&wrong_auth), ..valid }));
    }

    #[test]
    fn dev_proxy_allows_vite_origin_with_client_header() {
        let guard = test_guard(true);
        let dev_caller = CallerMeta {
            peer_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            host: Some("localhost:5173"),
            origin: Some("http://localhost:5173"),
            sec_fetch_site: Some("same-origin"),
            authorization: None,
            client_header: Some("web"),
        };
        assert!(guard.is_api_allowed(dev_caller));
        assert!(!guard.is_api_allowed(CallerMeta { client_header: None, ..dev_caller }));
        assert!(!guard.is_api_allowed(CallerMeta { origin: Some("http://localhost:3000"), ..dev_caller }));
        assert!(!guard.is_api_allowed(CallerMeta { sec_fetch_site: Some("cross-site"), ..dev_caller }));
    }

    #[test]
    fn asset_guard_allows_initial_navigation_without_bearer_or_same_origin() {
        let guard = test_guard(false);
        assert!(guard.is_asset_allowed(CallerMeta {
            peer_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            host: Some("127.0.0.1:8787"),
            origin: None,
            sec_fetch_site: Some("none"),
            authorization: None,
            client_header: None,
        }));
    }
}
