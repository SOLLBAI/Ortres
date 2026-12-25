//! Node's `fetch` connects directly unless Node was started to use the environment's proxy
//! (`apps/server/src/outboundHttp.ts`). `reqwest` reads `HTTP_PROXY` by itself, so a client that
//! stands in for `fetch` asks here and otherwise calls `no_proxy`.

/// Whether Node was started with `NODE_USE_ENV_PROXY=1`, or `--use-env-proxy` in `NODE_OPTIONS`.
/// For a client that serves many addresses.
pub fn node_uses_environment_proxy(variable: impl Fn(&str) -> Option<String>) -> bool {
    variable("NODE_USE_ENV_PROXY").as_deref() == Some("1")
        || variable("NODE_OPTIONS").is_some_and(|options| {
            options
                .split_whitespace()
                .any(|option| option == "--use-env-proxy")
        })
}

/// The proxy Node's `fetch` would send a request for `url` through, with the rules of undici's
/// `EnvHttpProxyAgent`; `None` for a direct connection. `reqwest`'s own reading of these variables
/// differs, `NO_PROXY` most of all.
pub fn environment_proxy(url: &str, variable: impl Fn(&str) -> Option<String>) -> Option<String> {
    if !node_uses_environment_proxy(&variable) {
        return None;
    }
    // The lower-case name wins, also when it is set to nothing.
    let either = |name: &str| variable(name).or_else(|| variable(&name.to_ascii_uppercase()));
    let set = |name: &str| either(name).filter(|value| !value.is_empty());
    let url = url::Url::parse(url).ok()?;
    let proxy = match url.scheme() {
        "https" => set("https_proxy").or_else(|| set("http_proxy")),
        "http" => set("http_proxy"),
        _ => None,
    }?;
    (!excluded(&url, &either("no_proxy").unwrap_or_default())).then_some(proxy)
}

/// [`environment_proxy`] for a server that may be on this machine, which is always reached
/// directly: the credentials sent to it must not leave the machine.
pub fn proxy_unless_this_machine(
    url: &str,
    variable: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    if url::Url::parse(url).is_ok_and(|url| is_this_machine(&url)) {
        return None;
    }
    environment_proxy(url, variable)
}

fn host_of(url: &url::Url) -> &str {
    let host = url.host_str().unwrap_or_default();
    host.trim_start_matches('[').trim_end_matches(']')
}

fn without_final_dot(name: &str) -> &str {
    match name.strip_suffix('.') {
        Some(shorter) if !shorter.is_empty() => shorter,
        _ => name,
    }
}

/// Whether `NO_PROXY` names the server of `url`.
fn excluded(url: &url::Url, no_proxy: &str) -> bool {
    let host = without_final_dot(host_of(url));
    let port = url.port_or_known_default().map(u32::from);
    no_proxy
        .split(|between: char| between == ',' || between.is_whitespace())
        .filter(|entry| !entry.is_empty())
        .any(|entry| {
            let (name, only_port) = name_and_port(entry);
            if only_port.is_some_and(|only| only != 0 && Some(only) != port) {
                return false;
            }
            if name == "*" {
                return true;
            }
            // `*.example.com` is the subdomains; `example.com` and `.example.com` both too.
            let wildcard = name.starts_with('*');
            let name = name
                .strip_prefix("*.")
                .or_else(|| name.strip_prefix('.'))
                .unwrap_or(name);
            let name = without_final_dot(name).to_lowercase();
            (!wildcard && host == name) || host.ends_with(&format!(".{name}"))
        })
}

/// `host`, `host:port`, `[v6]`, `[v6]:port` or a bare IPv6 address.
fn name_and_port(entry: &str) -> (&str, Option<u32>) {
    let number = |port: &str| {
        (!port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| port.parse().unwrap_or(u32::MAX))
    };
    if let Some((name, port)) = entry
        .strip_prefix('[')
        .and_then(|rest| rest.rsplit_once("]:"))
        && let Some(port) = number(port)
    {
        return (name, Some(port));
    }
    let bare = entry
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(entry);
    match bare.split_once(':') {
        Some((name, port)) if !name.is_empty() => match number(port) {
            Some(port) => (name, Some(port)),
            None => (bare, None),
        },
        _ => (bare, None),
    }
}

fn is_this_machine(url: &url::Url) -> bool {
    let host = without_final_dot(host_of(url));
    host == "localhost"
        || host.ends_with(".localhost")
        || host.parse::<std::net::IpAddr>().is_ok_and(|ip| {
            // `::ffff:127.0.0.1` is 127.0.0.1.
            let ip = ip.to_canonical();
            ip.is_loopback() || ip.is_unspecified()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn environment<'a>(set: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            set.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    #[test]
    fn the_proxy_is_used_only_when_node_is_asked_to() {
        let proxy = ("https_proxy", "http://proxy:1");
        assert!(!node_uses_environment_proxy(environment(&[proxy])));
        assert_eq!(
            environment_proxy("https://forge.example", environment(&[proxy])),
            None
        );
        for asked in [
            ("NODE_USE_ENV_PROXY", "1"),
            ("NODE_OPTIONS", "--enable-source-maps --use-env-proxy"),
        ] {
            assert_eq!(
                environment_proxy("https://forge.example", environment(&[proxy, asked])),
                Some("http://proxy:1".to_owned())
            );
        }
    }

    #[test]
    fn picks_the_proxy_as_undici_does() {
        let asked = ("NODE_USE_ENV_PROXY", "1");
        let both = [
            asked,
            ("HTTP_PROXY", "upper"),
            ("http_proxy", "lower"),
            ("ALL_PROXY", "all"),
        ];
        // The lower-case name first, HTTP's proxy for HTTPS when it has none, never ALL_PROXY.
        for url in ["http://forge.example", "https://forge.example"] {
            assert_eq!(
                environment_proxy(url, environment(&both)),
                Some("lower".to_owned())
            );
        }
        assert_eq!(
            environment_proxy(
                "http://forge.example",
                environment(&[asked, ("ALL_PROXY", "all"), ("HTTPS_PROXY", "secure")])
            ),
            None
        );
    }

    #[test]
    fn reads_no_proxy_as_undici_does() {
        let direct = |url: &str, no_proxy: &str| {
            let set = [
                ("NODE_USE_ENV_PROXY", "1"),
                ("HTTP_PROXY", "proxy"),
                ("NO_PROXY", no_proxy),
            ];
            environment_proxy(url, environment(&set)).is_none()
        };
        assert!(direct("http://forge.corp:3000", "other forge.corp:3000"));
        assert!(!direct("http://forge.corp:4000", "forge.corp:3000"));
        assert!(direct("http://forge.corp", "forge.corp:80"));
        assert!(direct("http://git.forge.corp", "*.forge.corp"));
        assert!(!direct("http://forge.corp", "*.forge.corp"));
        assert!(direct("http://git.forge.corp", ".forge.corp"));
        assert!(direct("http://forge.corp.", "Forge.Corp"));
        assert!(!direct("http://otherforge.corp", "forge.corp"));
        assert!(direct("http://[::1]:3000", "::1"));
        assert!(direct("http://[fd00::1]:3000", "[fd00::1]:3000"));
        assert!(direct("http://anything", "a,*"));
        assert!(!direct("http://10.0.0.5", "10.0.0.0/8"));
    }

    #[test]
    fn a_server_on_this_machine_is_never_reached_through_the_proxy() {
        let set = [("NODE_USE_ENV_PROXY", "1"), ("HTTP_PROXY", "proxy")];
        for url in [
            "http://127.0.0.1:3000/mcp",
            "http://[::1]:3000/mcp",
            "http://0.0.0.0:3000/mcp",
            "http://localhost:3000/mcp",
            "http://app.localhost/mcp",
            "http://localhost.:3000/mcp",
            "http://[::ffff:127.0.0.1]:3000/mcp",
        ] {
            assert_eq!(
                proxy_unless_this_machine(url, environment(&set)),
                None,
                "{url}"
            );
        }
        assert!(proxy_unless_this_machine("http://forge.example", environment(&set)).is_some());
    }
}
