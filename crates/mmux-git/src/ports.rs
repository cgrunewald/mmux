//! Listening TCP ports: `/proc/net/tcp{,6}` on Linux, `lsof` elsewhere.

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenPort {
    pub port: u16,
    /// Local address as printed (`127.0.0.1`, `::`, `*`).
    pub addr: String,
    pub pid: Option<u32>,
    pub command: Option<String>,
}

/// Parse one `/proc/net/tcp` or `/proc/net/tcp6` file: LISTEN (`0A`) sockets.
pub fn parse_proc_net_tcp(text: &str, v6: bool) -> Vec<ListenPort> {
    parse_proc_for_user(text, v6, None)
}

fn parse_proc_for_user(text: &str, v6: bool, uid: Option<u32>) -> Vec<ListenPort> {
    let mut out = Vec::new();
    for line in text.lines().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 4 || f[3] != "0A" {
            continue;
        }
        // /proc/net/tcp field 8 is the socket owner, even when /proc/pid
        // isn't readable. Unknown ownership is only shown in URL-only mode.
        if uid.is_some() && f.get(7).and_then(|v| v.parse().ok()) != uid {
            continue;
        }
        let Some((addr_hex, port_hex)) = f[1].split_once(':') else {
            continue;
        };
        let Ok(port) = u16::from_str_radix(port_hex, 16) else {
            continue;
        };
        out.push(ListenPort {
            port,
            addr: proc_addr(addr_hex, v6),
            pid: None,
            command: None,
        });
    }
    out
}

fn proc_addr(hex: &str, v6: bool) -> String {
    let bytes: Vec<u8> = (0..hex.len() / 2)
        .filter_map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok())
        .collect();
    if !v6 && bytes.len() == 4 {
        // Host byte order (little endian) u32.
        std::net::Ipv4Addr::new(bytes[3], bytes[2], bytes[1], bytes[0]).to_string()
    } else if v6 && bytes.len() == 16 {
        let mut b = [0u8; 16];
        for w in 0..4 {
            for k in 0..4 {
                b[w * 4 + k] = bytes[w * 4 + 3 - k];
            }
        }
        std::net::Ipv6Addr::from(b).to_string()
    } else {
        hex.to_owned()
    }
}

/// Parse `lsof -iTCP -sTCP:LISTEN -nP -F pcn` output.
pub fn parse_lsof(text: &str) -> Vec<ListenPort> {
    let mut out = Vec::new();
    let (mut pid, mut cmd) = (None, None);
    for line in text.lines() {
        let (tag, val) = line.split_at(line.len().min(1));
        match tag {
            "p" => {
                pid = val.parse().ok();
                cmd = None;
            }
            "c" => cmd = Some(val.to_owned()),
            "n" => {
                if let Some((addr, port)) = val.rsplit_once(':') {
                    if let Ok(port) = port.parse() {
                        out.push(ListenPort {
                            port,
                            addr: addr.trim_matches(|c| c == '[' || c == ']').to_owned(),
                            pid,
                            command: cmd.clone(),
                        });
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// All listening TCP ports on this host, one entry per port (blocking).
pub fn listening_ports() -> Vec<ListenPort> {
    listeners_for_user(None)
}

pub(crate) fn listeners_for_user(uid: Option<u32>) -> Vec<ListenPort> {
    let mut all = Vec::new();
    let mut have_proc = false;
    for (f, v6) in [("/proc/net/tcp", false), ("/proc/net/tcp6", true)] {
        if let Ok(t) = std::fs::read_to_string(f) {
            have_proc = true;
            all.extend(parse_proc_for_user(&t, v6, uid));
        }
    }
    if !have_proc {
        let mut cmd = std::process::Command::new("lsof");
        if let Some(uid) = uid {
            cmd.args(["-a", "-u"]).arg(uid.to_string());
        }
        if let Ok(o) = cmd
            .args(["-iTCP", "-sTCP:LISTEN", "-nP", "-F", "pcn"])
            .output()
        {
            all.extend(parse_lsof(&String::from_utf8_lossy(&o.stdout)));
        }
    }
    let mut by_port: BTreeMap<u16, ListenPort> = BTreeMap::new();
    for p in all {
        by_port.entry(p.port).or_insert(p);
    }
    by_port.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_net_tcp_listen_only() {
        let t = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   \
                 0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 1 1 0000\n   \
                 1: 00000000:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 2 1 0000\n   \
                 2: 0100007F:A1B2 0100007F:1F90 01 00000000:00000000 00:00000000 00000000  1000        0 3 1 0000\n";
        let v = parse_proc_net_tcp(t, false);
        assert_eq!(v.len(), 2);
        assert_eq!(parse_proc_for_user(t, false, Some(1000)), v[..1]);
        assert!(parse_proc_for_user(t, false, Some(999)).is_empty());
        assert_eq!((v[0].port, v[0].addr.as_str()), (8080, "127.0.0.1"));
        assert_eq!((v[1].port, v[1].addr.as_str()), (22, "0.0.0.0"));
        let t6 = "header\n 0: 00000000000000000000000001000000:0BB8 00000000000000000000000000000000:0000 0A x\n";
        let v6 = parse_proc_net_tcp(t6, true);
        assert_eq!((v6[0].port, v6[0].addr.as_str()), (3000, "::1"));
    }

    #[test]
    fn lsof_fields() {
        let t = "p123\ncnode\nn127.0.0.1:3000\nn[::1]:3000\np456\ncpython3\nn*:8000\n";
        let v = parse_lsof(t);
        assert_eq!(v.len(), 3);
        assert_eq!(
            (v[0].port, v[0].pid, v[0].command.as_deref()),
            (3000, Some(123), Some("node"))
        );
        assert_eq!(v[1].addr, "::1");
        assert_eq!(
            (v[2].port, v[2].addr.as_str(), v[2].command.as_deref()),
            (8000, "*", Some("python3"))
        );
    }

    #[test]
    fn finds_own_listener() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(listening_ports().iter().any(|p| p.port == port));
        assert!(listeners_for_user(Some(unsafe { libc::geteuid() })).iter().any(|p| p.port == port));
    }
}
