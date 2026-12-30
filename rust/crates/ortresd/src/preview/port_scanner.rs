#![allow(dead_code)]

//! Port of `apps/server/src/preview/PortScanner.ts`: its two shared listener parsers here, the
//! other parsers in `parse`, the service in `discovery`, what it needs of this host in `live`, and
//! its RPCs, with what Node sends of its terminals and agents, in `rpc`.

pub mod discovery;
#[cfg(test)]
mod golden_tests;
pub mod live;
mod parse;
pub mod rpc;
#[cfg(test)]
pub(crate) mod testkit;
#[cfg(test)]
mod tests;

use std::collections::HashSet;

use ortres_shared::js_text::js_trim;
use ortres_shared::preview::LSOF_LOCAL_HOST_TOKENS;

/// `Number.parseInt(text, radix)`, for the digits of a port.
fn parse_port(text: &str, radix: u32) -> Option<u16> {
    let text = js_trim(text);
    let end = text
        .find(|digit: char| !digit.is_digit(radix))
        .unwrap_or(text.len());
    let port = u16::from_str_radix(&text[..end], radix).ok()?;
    (port > 0).then_some(port)
}

fn parse_port_from_lsof_name(name: &str) -> Option<u16> {
    let name = js_trim(name.split(' ').next()?);
    let (host, port) = name.rsplit_once(':')?;
    if !LSOF_LOCAL_HOST_TOKENS.contains(&host) {
        return None;
    }
    parse_port(port, 10)
}

/// Ports with a loopback or wildcard listener in `lsof -F n` output.
pub fn parse_lsof_listening_ports(raw: &str) -> Vec<u16> {
    let mut seen = HashSet::new();
    raw.split('\n')
        .filter_map(|line| parse_port_from_lsof_name(line.strip_prefix('n')?))
        .filter(|port| seen.insert(*port))
        .collect()
}

const PROC_TCP_LISTEN: &str = "0A";

/// Each 32-bit word of the hex address is little-endian.
fn proc_local_address(hex: &str) -> bool {
    match hex.len() {
        8 => hex == "00000000" || hex == "0100007F",
        32 => {
            hex == "0".repeat(32)
                || hex == format!("{}01000000", "0".repeat(24))
                || hex
                    .strip_prefix(&format!("{}FFFF0000", "0".repeat(16)))
                    .is_some_and(proc_local_address)
        }
        _ => false,
    }
}

/// A listener of `/proc/net/tcp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcNetTcpListener {
    pub port: u16,
    pub inode: String,
}

/// `parseProcNetTcp`.
pub fn parse_proc_net_tcp(raw: &str) -> Vec<ProcNetTcpListener> {
    let listener = |line: &str| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let mut local = fields.get(1)?.split(':');
        let (address, port) = (local.next()?, local.next()?);
        if *fields.get(3)? != PROC_TCP_LISTEN || !proc_local_address(&address.to_uppercase()) {
            return None;
        }
        Some(ProcNetTcpListener {
            port: parse_port(port, 16)?,
            inode: (*fields.get(9)?).to_owned(),
        })
    };
    raw.split('\n').skip(1).filter_map(listener).collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod listener_tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn reads_local_listeners_from_lsof_once_each() {
        let raw = "p500\nf5\nn*:5000\nn127.0.0.1:8321\nn[::1]:8793\nn192.168.1.20:9999\nn*:5000\nnlocalhost:1337 (LISTEN)\nn*:0\nn*:65536\nn*:http\nnpipe\n";
        assert_eq!(parse_lsof_listening_ports(raw), [5000, 8321, 8793, 1337]);
        assert_eq!(parse_lsof_listening_ports(""), Vec::<u16>::new());
    }

    #[test]
    fn reads_local_listeners_from_proc() {
        let zeros = "0".repeat(24);
        let row = |address: &str, state: &str, inode: &str| {
            format!(
                "   0: {address} 00000000:0000 {state} 00000000:00000000 00:00000000 00000000  1000        0 {inode}\n"
            )
        };
        let raw = [
            "  sl  local_address rem_address   st\n".to_owned(),
            row("00000000:1F5E", "0A", "5001"),
            row("0100007F:1538", "0A", "5002"),
            // Connected, not listening.
            row("0100007F:1539", "01", "5003"),
            // A LAN address.
            row("1401A8C0:270F", "0A", "5004"),
            row(&format!("{zeros}00000000:1F40"), "0A", "5005"),
            row(&format!("{zeros}01000000:1F41"), "0A", "5006"),
            row("0000000000000000ffff00000100007F:1F42", "0A", "5007"),
            row("0000000000000000FFFF00001401A8C0:1F43", "0A", "5008"),
            row("00000000:0000", "0A", "5009"),
            row("00000000:1F44", "0A", ""),
        ]
        .concat();
        let found: Vec<(u16, String)> = parse_proc_net_tcp(&raw)
            .into_iter()
            .map(|listener| (listener.port, listener.inode))
            .collect();
        let expected = [
            (8030, "5001"),
            (5432, "5002"),
            (8000, "5005"),
            (8001, "5006"),
            (8002, "5007"),
        ];
        assert_eq!(
            found,
            expected.map(|(port, inode)| (port, inode.to_owned()))
        );
    }
}
