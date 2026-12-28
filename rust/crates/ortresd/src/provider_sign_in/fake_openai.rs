//! Where a scenario's stand-in for OpenAI's sign-in is. Only a build with `fake-openai` has this.

use std::net::{Ipv4Addr, SocketAddrV4};

pub const ORIGIN_ENV: &str = "ORTRESD_FAKE_OPENAI";

/// Nothing for an address that is not exactly `http://127.0.0.1:<port>`.
pub fn discovery_url(origin: &str) -> Option<String> {
    let address: SocketAddrV4 = origin.strip_prefix("http://")?.parse().ok()?;
    let is_local = *address.ip() == Ipv4Addr::LOCALHOST && address.port() != 0;
    is_local.then(|| format!("http://{address}/.well-known/openid-configuration"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_only_a_port_of_this_machine() {
        assert_eq!(
            discovery_url("http://127.0.0.1:4310").as_deref(),
            Some("http://127.0.0.1:4310/.well-known/openid-configuration")
        );
        for refused in [
            "",
            "http://127.0.0.1",
            "http://127.0.0.1:0",
            "http://127.0.0.1:4310/",
            "http://127.0.0.1:4310@example.test",
            "http://127.0.0.1:4310.example.test",
            "http://127.0.0.2:4310",
            "http://localhost:4310",
            "https://127.0.0.1:4310",
            "https://auth.openai.com",
        ] {
            assert_eq!(discovery_url(refused), None, "{refused}");
        }
    }
}
