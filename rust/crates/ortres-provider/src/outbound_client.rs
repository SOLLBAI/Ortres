//! `reqwest` clients that reach a server the way Node's `fetch` does: through the environment's
//! proxy only when Node was told to use it. See `ortres_shared::outbound_proxy`.

use ortres_shared::outbound_proxy::{
    environment_proxy, node_uses_environment_proxy, proxy_unless_this_machine,
};

fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// `proxy` is asked for every address a client connects to, also those it is redirected to.
fn through(
    proxy: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
) -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder();
    if node_uses_environment_proxy(variable) {
        builder.proxy(reqwest::Proxy::custom(move |url| proxy(url.as_str())))
    } else {
        builder.no_proxy()
    }
}

pub fn client_builder() -> reqwest::ClientBuilder {
    through(|url| environment_proxy(url, variable))
}

/// [`client_builder`] for a server that is meant to be on this machine, which is then reached
/// directly even when Node was told to use the proxy.
pub fn client_builder_direct_to_this_machine() -> reqwest::ClientBuilder {
    through(|url| proxy_unless_this_machine(url, variable))
}

/// `reqwest::Client::new` over [`client_builder`].
pub fn client() -> reqwest::Client {
    // Fails only where `Client::new` panics.
    client_builder()
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
pub(crate) mod tests {
    use std::time::Duration;

    use super::*;

    pub(crate) const BEHIND_A_PROXY: &str = "ORTRES_BEHIND_A_PROXY";

    /// Runs `name` again in a process whose environment names a proxy, and returns how many
    /// connections that proxy got. A process of its own, so that no other test sees the variables.
    pub(crate) fn connections_to_a_proxy(module: &str, name: &str, also: &[(&str, &str)]) -> usize {
        let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        proxy.set_nonblocking(true).unwrap();
        let address = format!("http://{}", proxy.local_addr().unwrap());
        let (_, module) = module.split_once("::").unwrap();
        let mut second = std::process::Command::new(std::env::current_exe().unwrap());
        second
            .args(["--exact", &format!("{module}::{name}"), "--nocapture"])
            .env(BEHIND_A_PROXY, "1");
        for variable in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
            second
                .env(variable, &address)
                .env(variable.to_lowercase(), &address);
        }
        for variable in [
            "NO_PROXY",
            "no_proxy",
            "NODE_USE_ENV_PROXY",
            "NODE_OPTIONS",
            "REQUEST_METHOD",
        ] {
            second.env_remove(variable);
        }
        second.envs(also.iter().copied());
        let done = second.output().unwrap();
        let output = String::from_utf8_lossy(&done.stdout);
        let connections = std::iter::from_fn(|| proxy.accept().ok()).count();
        // A filter that matches nothing also succeeds.
        assert!(
            connections > 0 || (done.status.success() && output.contains("1 passed")),
            "{output}{}",
            String::from_utf8_lossy(&done.stderr)
        );
        connections
    }

    /// Answers one request with an empty 200 and returns the server's address.
    pub(crate) fn one_answer() -> String {
        use std::io::{Read as _, Write as _};

        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", server.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut socket, _) = server.accept().unwrap();
            let mut request = [0; 4096];
            let _ = socket.read(&mut request).unwrap();
            socket
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                .unwrap();
        });
        url
    }

    #[tokio::test]
    async fn a_proxy_in_the_environment_sees_no_request_of_a_client() {
        if std::env::var_os(BEHIND_A_PROXY).is_none() {
            let name = "a_proxy_in_the_environment_sees_no_request_of_a_client";
            assert_eq!(connections_to_a_proxy(module_path!(), name, &[]), 0);
            // Told to use the proxy, `NO_PROXY` still keeps this server off it.
            let asked = [("NODE_USE_ENV_PROXY", "1"), ("NO_PROXY", "127.0.0.1")];
            assert_eq!(connections_to_a_proxy(module_path!(), name, &asked), 0);
            return;
        }
        let asked = client().get(one_answer()).bearer_auth("test").send();
        let answered = tokio::time::timeout(Duration::from_secs(30), asked);
        assert_eq!(answered.await.unwrap().unwrap().status(), 200);
    }
}
