//! Shared URL and IP policy for 11Browser.
//!
//! Every outbound request (HTTP client, JS ops, interceptor rewrites,
//! redirects) must pass through this crate. By default private, loopback,
//! link-local, CGNAT, multicast and other special-purpose ranges are denied,
//! including IPv4 addresses embedded in IPv6 (mapped, NAT64, 6to4, Teredo).

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};

use url::{Host, Url};

/// Why a destination was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SsrfError {
    #[error("scheme `{0}` is not allowed")]
    Scheme(String),
    #[error("url has no host")]
    NoHost,
    #[error("host `{0}` is a local name")]
    LocalName(String),
    #[error("address {0} is in a blocked range")]
    BlockedAddr(IpAddr),
    #[error("could not resolve `{host}`: {reason}")]
    Resolve { host: String, reason: String },
    #[error("`{0}` resolved to no addresses")]
    NoAddresses(String),
}

/// Policy knobs. The default denies all non-public destinations.
#[derive(Debug, Clone, Copy, Default)]
pub struct Policy {
    /// Opt-in escape hatch (`--allow-private-network`).
    pub allow_private_network: bool,
}

/// Name resolution seam so DNS-time checks can be tested without a network.
pub trait Resolver {
    fn resolve(&self, host: &str, port: u16) -> io::Result<Vec<IpAddr>>;
}

/// Resolver backed by the operating system.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemResolver;

impl Resolver for SystemResolver {
    fn resolve(&self, host: &str, port: u16) -> io::Result<Vec<IpAddr>> {
        Ok((host, port).to_socket_addrs()?.map(|a| a.ip()).collect())
    }
}

impl Policy {
    /// Allow private networks (opt-in).
    pub fn permissive() -> Self {
        Self {
            allow_private_network: true,
        }
    }

    /// Check scheme and, for literal hosts, the address. Domain names are
    /// only name-checked here; call [`Policy::resolve_checked`] before
    /// connecting so the resolved addresses are validated too.
    pub fn check_url(&self, url: &Url) -> Result<(), SsrfError> {
        match url.scheme() {
            "http" | "https" | "ws" | "wss" => {}
            other => return Err(SsrfError::Scheme(other.to_owned())),
        }
        let host = url.host().ok_or(SsrfError::NoHost)?;
        if self.allow_private_network {
            return Ok(());
        }
        match host {
            Host::Ipv4(ip) => self.check_ip(IpAddr::V4(ip)),
            Host::Ipv6(ip) => self.check_ip(IpAddr::V6(ip)),
            Host::Domain(name) => {
                let lower = name.trim_end_matches('.').to_ascii_lowercase();
                if lower == "localhost" || lower.ends_with(".localhost") {
                    Err(SsrfError::LocalName(lower))
                } else {
                    Ok(())
                }
            }
        }
    }

    /// Check one address against the deny set.
    pub fn check_ip(&self, ip: IpAddr) -> Result<(), SsrfError> {
        if self.allow_private_network || !is_blocked(ip) {
            Ok(())
        } else {
            Err(SsrfError::BlockedAddr(ip))
        }
    }

    /// Resolve the URL's host and validate every address. Returns the
    /// validated socket addresses; connect to these exact addresses so a
    /// second DNS lookup cannot rebind to a private IP.
    pub fn resolve_checked(
        &self,
        url: &Url,
        resolver: &dyn Resolver,
    ) -> Result<Vec<SocketAddr>, SsrfError> {
        self.check_url(url)?;
        let port = url
            .port_or_known_default()
            .ok_or_else(|| SsrfError::Scheme(url.scheme().to_owned()))?;
        let ips: Vec<IpAddr> = match url.host().ok_or(SsrfError::NoHost)? {
            Host::Ipv4(ip) => vec![IpAddr::V4(ip)],
            Host::Ipv6(ip) => vec![IpAddr::V6(ip)],
            Host::Domain(name) => resolver
                .resolve(name, port)
                .map_err(|e| SsrfError::Resolve {
                    host: name.to_owned(),
                    reason: e.to_string(),
                })?,
        };
        if ips.is_empty() {
            return Err(SsrfError::NoAddresses(
                url.host_str().unwrap_or("").to_owned(),
            ));
        }
        // Strict: one bad address rejects the whole answer set.
        for ip in &ips {
            self.check_ip(*ip)?;
        }
        Ok(ips
            .into_iter()
            .map(|ip| SocketAddr::new(ip, port))
            .collect())
    }
}

/// True if the address must not be reached with the default policy.
pub fn is_blocked(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_v4(v4),
        IpAddr::V6(v6) => is_blocked_v6(v6),
    }
}

fn is_blocked_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    a == 0 // 0.0.0.0/8 "this network"
        || a == 10 // RFC1918
        || (a == 100 && (64..=127).contains(&b)) // CGNAT 100.64/10
        || a == 127 // loopback
        || (a == 169 && b == 254) // link-local, cloud metadata
        || (a == 172 && (16..=31).contains(&b)) // RFC1918
        || (a == 192 && b == 0 && c == 0) // IETF protocol assignments
        || (a == 192 && b == 0 && c == 2) // TEST-NET-1
        || (a == 192 && b == 88 && c == 99) // 6to4 relay anycast
        || (a == 192 && b == 168) // RFC1918
        || (a == 198 && (b == 18 || b == 19)) // benchmarking
        || (a == 198 && b == 51 && c == 100) // TEST-NET-2
        || (a == 203 && b == 0 && c == 113) // TEST-NET-3
        || a >= 224 // multicast, reserved, broadcast
}

fn is_blocked_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    let o = ip.octets();

    if ip.is_unspecified() || ip.is_loopback() {
        return true;
    }
    // IPv4-mapped ::ffff:a.b.c.d
    if s[..5] == [0, 0, 0, 0, 0] && s[5] == 0xffff {
        return is_blocked_v4(v4_from(&o[12..16]));
    }
    // IPv4-compatible (deprecated) ::a.b.c.d
    if s[..6] == [0, 0, 0, 0, 0, 0] {
        return true;
    }
    // NAT64 well-known 64:ff9b::/96
    if s[0] == 0x0064 && s[1] == 0xff9b && s[2..6] == [0, 0, 0, 0] {
        return is_blocked_v4(v4_from(&o[12..16]));
    }
    // NAT64 local-use 64:ff9b:1::/48
    if s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 1 {
        return true;
    }
    // 6to4 2002::/16, IPv4 in bits 16..48
    if s[0] == 0x2002 {
        return is_blocked_v4(v4_from(&o[2..6]));
    }
    // Teredo 2001:0000::/32: server v4 at 4..8, client v4 is bitwise-inverted in 12..16
    if s[0] == 0x2001 && s[1] == 0 {
        let server = v4_from(&o[4..8]);
        let client = Ipv4Addr::new(!o[12], !o[13], !o[14], !o[15]);
        return is_blocked_v4(server) || is_blocked_v4(client);
    }
    (s[0] & 0xfe00) == 0xfc00 // unique local fc00::/7
        || (s[0] & 0xffc0) == 0xfe80 // link-local fe80::/10
        || (s[0] & 0xffc0) == 0xfec0 // site-local (deprecated) fec0::/10
        || (s[0] & 0xff00) == 0xff00 // multicast ff00::/8
        || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
        || (s[0] == 0x2001 && s[1] == 0x0002 && s[2] == 0) // benchmarking
        || (s[0] == 0x0100 && s[1..4] == [0, 0, 0]) // discard-only 100::/64
}

fn v4_from(b: &[u8]) -> Ipv4Addr {
    Ipv4Addr::new(b[0], b[1], b[2], b[3])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }
    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn blocks_private_v4() {
        for s in [
            "0.0.0.0",
            "10.1.2.3",
            "100.64.0.1",
            "100.127.255.255",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.1",
            "192.0.2.5",
            "192.168.1.1",
            "198.18.0.1",
            "198.19.255.255",
            "198.51.100.1",
            "203.0.113.9",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
        ] {
            assert!(is_blocked(ip(s)), "{s} should be blocked");
        }
    }

    #[test]
    fn allows_public_v4_and_range_edges() {
        for s in [
            "8.8.8.8",
            "93.184.216.34",
            "100.63.255.255",
            "100.128.0.1",
            "172.15.255.255",
            "172.32.0.1",
            "198.17.0.1",
            "198.20.0.1",
            "223.255.255.254",
        ] {
            assert!(!is_blocked(ip(s)), "{s} should be allowed");
        }
    }

    #[test]
    fn blocks_special_v6() {
        for s in [
            "::",
            "::1",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "2001:db8::1",
            "2001:2::1",
            "100::1",
            "::10.0.0.1",
        ] {
            assert!(is_blocked(ip(s)), "{s} should be blocked");
        }
    }

    #[test]
    fn allows_public_v6() {
        for s in ["2606:4700:4700::1111", "2001:4860:4860::8888"] {
            assert!(!is_blocked(ip(s)), "{s} should be allowed");
        }
    }

    #[test]
    fn blocks_v4_mapped() {
        assert!(is_blocked(ip("::ffff:127.0.0.1")));
        assert!(is_blocked(ip("::ffff:169.254.169.254")));
        assert!(is_blocked(ip("::ffff:10.0.0.1")));
        assert!(!is_blocked(ip("::ffff:8.8.8.8")));
    }

    #[test]
    fn blocks_nat64() {
        assert!(is_blocked(ip("64:ff9b::7f00:1"))); // 127.0.0.1
        assert!(is_blocked(ip("64:ff9b::a9fe:a9fe"))); // 169.254.169.254
        assert!(is_blocked(ip("64:ff9b:1::1"))); // local-use
        assert!(!is_blocked(ip("64:ff9b::808:808"))); // 8.8.8.8
    }

    #[test]
    fn blocks_6to4() {
        assert!(is_blocked(ip("2002:7f00:1::"))); // 127.0.0.1
        assert!(is_blocked(ip("2002:c0a8:101::1"))); // 192.168.1.1
        assert!(!is_blocked(ip("2002:0808:0808::1"))); // 8.8.8.8
    }

    #[test]
    fn blocks_teredo() {
        // server 8.8.8.8, client 127.0.0.1 (inverted: 80ff:fffe)
        assert!(is_blocked(ip("2001:0:808:808::80ff:fffe")));
        // server 10.0.0.1, client 8.8.8.8 (inverted: f7f7:f7f7)
        assert!(is_blocked(ip("2001:0:a00:1::f7f7:f7f7")));
        // server 8.8.8.8, client 1.1.1.1 (inverted: fefe:fefe)
        assert!(!is_blocked(ip("2001:0:808:808::fefe:fefe")));
    }

    #[test]
    fn url_scheme_gate() {
        let p = Policy::default();
        assert!(p.check_url(&url("https://example.com/")).is_ok());
        assert!(p.check_url(&url("wss://example.com/")).is_ok());
        for u in [
            "file:///etc/passwd",
            "ftp://example.com/",
            "gopher://example.com/",
        ] {
            assert!(
                matches!(p.check_url(&url(u)), Err(SsrfError::Scheme(_))),
                "{u}"
            );
        }
    }

    #[test]
    fn url_literal_hosts() {
        let p = Policy::default();
        for u in [
            "http://127.0.0.1/",
            "http://[::1]/",
            "http://169.254.169.254/latest/meta-data/",
            "http://[::ffff:127.0.0.1]/",
            "http://10.0.0.1:8080/",
        ] {
            assert!(
                matches!(p.check_url(&url(u)), Err(SsrfError::BlockedAddr(_))),
                "{u}"
            );
        }
    }

    #[test]
    fn url_obfuscated_ipv4_forms_are_normalized() {
        let p = Policy::default();
        for u in [
            "http://2130706433/", // decimal
            "http://0x7f.1/",     // hex + short
            "http://0177.0.0.1/", // octal
            "http://127.1/",      // short
        ] {
            assert!(p.check_url(&url(u)).is_err(), "{u}");
        }
    }

    #[test]
    fn url_local_names() {
        let p = Policy::default();
        for u in [
            "http://localhost/",
            "http://LOCALHOST./",
            "http://app.localhost/",
        ] {
            assert!(
                matches!(p.check_url(&url(u)), Err(SsrfError::LocalName(_))),
                "{u}"
            );
        }
    }

    #[test]
    fn permissive_policy_allows_private_but_still_gates_scheme() {
        let p = Policy::permissive();
        assert!(p.check_url(&url("http://127.0.0.1:9222/")).is_ok());
        assert!(p.check_url(&url("http://localhost/")).is_ok());
        assert!(matches!(
            p.check_url(&url("file:///x")),
            Err(SsrfError::Scheme(_))
        ));
    }

    struct Fixed(Vec<IpAddr>);
    impl Resolver for Fixed {
        fn resolve(&self, _: &str, _: u16) -> io::Result<Vec<IpAddr>> {
            Ok(self.0.clone())
        }
    }
    struct Failing;
    impl Resolver for Failing {
        fn resolve(&self, _: &str, _: u16) -> io::Result<Vec<IpAddr>> {
            Err(io::Error::other("nxdomain"))
        }
    }

    #[test]
    fn dns_rebinding_to_private_is_rejected() {
        let p = Policy::default();
        let r = Fixed(vec![ip("127.0.0.1")]);
        let err = p
            .resolve_checked(&url("http://evil.example/"), &r)
            .unwrap_err();
        assert_eq!(err, SsrfError::BlockedAddr(ip("127.0.0.1")));
    }

    #[test]
    fn one_private_answer_rejects_the_set() {
        let p = Policy::default();
        let r = Fixed(vec![ip("93.184.216.34"), ip("10.0.0.5")]);
        assert!(p
            .resolve_checked(&url("http://mixed.example/"), &r)
            .is_err());
    }

    #[test]
    fn public_resolution_returns_pinned_addrs_with_default_port() {
        let p = Policy::default();
        let r = Fixed(vec![ip("93.184.216.34")]);
        let addrs = p.resolve_checked(&url("https://example.com/"), &r).unwrap();
        assert_eq!(addrs, vec![SocketAddr::new(ip("93.184.216.34"), 443)]);
    }

    #[test]
    fn resolve_errors_and_empty_answers() {
        let p = Policy::default();
        assert!(matches!(
            p.resolve_checked(&url("http://x.example/"), &Failing),
            Err(SsrfError::Resolve { .. })
        ));
        assert!(matches!(
            p.resolve_checked(&url("http://x.example/"), &Fixed(vec![])),
            Err(SsrfError::NoAddresses(_))
        ));
    }

    #[test]
    fn permissive_resolution_allows_private() {
        let p = Policy::permissive();
        let r = Fixed(vec![ip("127.0.0.1")]);
        assert!(p
            .resolve_checked(&url("http://dev.local:3000/"), &r)
            .is_ok());
    }
}
