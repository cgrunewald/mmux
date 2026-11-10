//! Tailscale addresses: QUIC listens on (and clients dial) the tailnet by
//! default. Detected by scanning interface addresses for Tailscale's ranges,
//! no `tailscale` CLI needed: IPv4 `100.64.0.0/10` (CGNAT), IPv6
//! `fd7a:115c:a1e0::/48`.
//!
//! Test hooks (never set in production): `$MMUX_TEST_IFADDRS` = a file of
//! interface addresses (one IP per line, optional `ifname ` prefix) used
//! instead of `getifaddrs`; `$MMUX_TEST_TAILNET_RANGES` = extra CIDRs counted
//! as tailnet (e.g. `127.0.0.0/8`, so loopback stands in for a tailnet).

use std::net::IpAddr;

/// `addr/prefix`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    pub addr: IpAddr,
    pub prefix: u8,
}

impl Cidr {
    pub fn parse(s: &str) -> Option<Cidr> {
        let (a, p) = s.trim().split_once('/')?;
        let addr: IpAddr = a.parse().ok()?;
        let prefix: u8 = p.parse().ok()?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        (prefix <= max).then_some(Cidr { addr, prefix })
    }

    pub fn contains(&self, ip: &IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(n), IpAddr::V4(i)) => {
                let m = if self.prefix == 0 { 0 } else { u32::MAX << (32 - self.prefix) };
                u32::from(n) & m == u32::from(*i) & m
            }
            (IpAddr::V6(n), IpAddr::V6(i)) => {
                let m = if self.prefix == 0 { 0 } else { u128::MAX << (128 - self.prefix) };
                u128::from(n) & m == u128::from(*i) & m
            }
            _ => false,
        }
    }
}

/// Tailscale's ranges (+ `$MMUX_TEST_TAILNET_RANGES`).
pub fn ranges() -> Vec<Cidr> {
    let mut v = vec![Cidr::parse("100.64.0.0/10").unwrap(), Cidr::parse("fd7a:115c:a1e0::/48").unwrap()];
    if let Ok(extra) = std::env::var("MMUX_TEST_TAILNET_RANGES") {
        v.extend(extra.split(',').filter_map(Cidr::parse));
    }
    v
}

pub fn is_tailnet(ip: &IpAddr, ranges: &[Cidr]) -> bool { ranges.iter().any(|c| c.contains(ip)) }

/// Only the tailnet addresses of `addrs`, IPv4 first, deduplicated.
pub fn pick(addrs: &[IpAddr], ranges: &[Cidr]) -> Vec<IpAddr> {
    let mut v: Vec<IpAddr> = addrs.iter().copied().filter(|a| is_tailnet(a, ranges)).collect();
    v.sort_by_key(|a| (a.is_ipv6(), *a));
    v.dedup();
    v
}

/// Every interface address of this machine (up interfaces), or the test file's.
pub fn interface_addrs() -> Vec<IpAddr> {
    if let Some(p) = std::env::var_os("MMUX_TEST_IFADDRS").filter(|p| !p.is_empty()) {
        return std::fs::read_to_string(p)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_whitespace().last().and_then(|w| w.parse().ok()))
            .collect();
    }
    let mut out = Vec::new();
    // SAFETY: getifaddrs/freeifaddrs pair; every pointer is checked before use.
    unsafe {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut p = head;
        while !p.is_null() {
            let ifa = &*p;
            p = ifa.ifa_next;
            if ifa.ifa_flags & libc::IFF_UP as u32 == 0 || ifa.ifa_addr.is_null() {
                continue;
            }
            match (*ifa.ifa_addr).sa_family as i32 {
                libc::AF_INET => {
                    let a = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    out.push(IpAddr::from(std::net::Ipv4Addr::from(u32::from_be(a.sin_addr.s_addr))));
                }
                libc::AF_INET6 => {
                    let a = &*(ifa.ifa_addr as *const libc::sockaddr_in6);
                    out.push(IpAddr::from(std::net::Ipv6Addr::from(a.sin6_addr.s6_addr)));
                }
                _ => {}
            }
        }
        libc::freeifaddrs(head);
    }
    out
}

/// This machine's tailnet addresses now.
pub fn local_tailnet_addrs() -> Vec<IpAddr> { pick(&interface_addrs(), &ranges()) }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_only_tailnet_addresses() {
        let ips: Vec<IpAddr> = ["192.168.1.5", "fd7a:115c:a1e0::1234", "100.101.102.103", "10.0.0.1", "127.0.0.1", "::1", "fe80::1", "100.128.0.1", "100.63.255.255", "100.64.0.1", "fd7a:115c:a1e1::1"]
            .iter()
            .map(|s| s.parse().unwrap())
            .collect();
        let r = vec![Cidr::parse("100.64.0.0/10").unwrap(), Cidr::parse("fd7a:115c:a1e0::/48").unwrap()];
        let got: Vec<String> = pick(&ips, &r).iter().map(|a| a.to_string()).collect();
        assert_eq!(got, ["100.64.0.1", "100.101.102.103", "fd7a:115c:a1e0::1234"]);
        assert!(pick(&["192.168.1.5".parse().unwrap()], &r).is_empty(), "no tailnet → nothing");
        assert!(Cidr::parse("1.2.3.4/33").is_none());
        assert!(Cidr::parse("127.0.0.0/8").unwrap().contains(&"127.0.0.1".parse().unwrap()));
    }
}
