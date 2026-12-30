//! `reqwest` clients that reach a server the way Node's `fetch` does: through the environment's
//! proxy only when Node was told to use it (see `ortres_shared::outbound_proxy`), and with the
//! certificates Node trusts beside the built-in ones. A client that is not made here takes these
//! from [`trusting`].

use std::ffi::OsStr;
use std::sync::{Arc, LazyLock, Once, PoisonError, RwLock};

use ortres_shared::outbound_proxy::{
    environment_proxy, node_uses_environment_proxy, proxy_unless_this_machine,
};

fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// What is trusted beside the built-in authorities.
#[derive(Clone, Default)]
struct Extra {
    pem: Arc<str>,
    roots: Arc<[reqwest::Certificate]>,
}

/// `None` until Node has sent its list, which can hold more than the file.
static SENT: RwLock<Option<Extra>> = RwLock::new(None);

/// Like Node, reads the file once.
static FROM_FILE: LazyLock<Extra> = LazyLock::new(|| {
    let (extra, warning) = read_extra(std::env::var_os("NODE_EXTRA_CA_CERTS").as_deref());
    if let Some(warning) = warning {
        eprintln!("Warning: {warning}");
    }
    extra
});

fn read_extra(file: Option<&OsStr>) -> (Extra, Option<String>) {
    let Some(file) = file.filter(|file| !file.is_empty()) else {
        return (Extra::default(), None);
    };
    let ignored = |reason: String| {
        let file = file.to_string_lossy();
        Some(format!(
            "Ignoring extra certs from `{file}`, load failed: {reason}"
        ))
    };
    match std::fs::read(file) {
        // The notes between the certificates can be in any encoding.
        Ok(text) => {
            let (extra, unusable) = parse_extra(&String::from_utf8_lossy(&text));
            let reason = format!("{unusable} of its certificates cannot be used");
            (extra, (unusable > 0).then(|| ignored(reason)).flatten())
        }
        Err(error) => (Extra::default(), ignored(error.to_string())),
    }
}

/// The certificates in `pem`, and how many of them cannot be used.
fn parse_extra(pem: &str) -> (Extra, usize) {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let blocks: Vec<_> = pem
        .split(BEGIN)
        .skip(1)
        .map(|block| {
            let (body, _) = block.split_once(END)?;
            reqwest::Certificate::from_pem(format!("{BEGIN}{body}{END}\n").as_bytes()).ok()
        })
        .collect();
    let found = blocks.len();
    let mut roots: Vec<_> = blocks.into_iter().flatten().collect();
    // One that cannot be used would fail every client.
    if !are_usable(&roots) {
        roots.retain(|root| are_usable(std::slice::from_ref(root)));
    }
    let unusable = found - roots.len();
    let extra = Extra {
        pem: pem.into(),
        roots: roots.into(),
    };
    (extra, unusable)
}

fn are_usable(roots: &[reqwest::Certificate]) -> bool {
    with_roots(reqwest::Client::builder(), roots)
        .build()
        .is_ok()
}

fn with_roots(
    builder: reqwest::ClientBuilder,
    roots: &[reqwest::Certificate],
) -> reqwest::ClientBuilder {
    roots
        .iter()
        .cloned()
        .fold(builder, |builder, root| builder.add_root_certificate(root))
}

fn extra() -> Extra {
    let sent = SENT.read().unwrap_or_else(PoisonError::into_inner).clone();
    sent.unwrap_or_else(|| FROM_FILE.clone())
}

/// Takes the list that Node trusts beside the built-in authorities, for the clients made from now
/// on and until it sends another.
pub fn trust(pem: &str) {
    let (extra, _) = parse_extra(pem);
    *SENT.write().unwrap_or_else(PoisonError::into_inner) = Some(extra);
}

/// PEM text of what is trusted beside the built-in authorities.
pub fn extra_certificates() -> Arc<str> {
    extra().pem
}

/// Whether Node was told to accept every certificate. No client here ever does.
pub fn node_accepts_every_certificate(variable: impl Fn(&str) -> Option<String>) -> bool {
    variable("NODE_TLS_REJECT_UNAUTHORIZED").as_deref() == Some("0")
}

const STILL_CHECKED: &str = "NODE_TLS_REJECT_UNAUTHORIZED=0 makes Node accept every certificate. \
    ortresd does not follow it and still checks them. To trust a private authority, set \
    NODE_EXTRA_CA_CERTS to its PEM file.";

/// Adds what is trusted beside the built-in authorities. Nothing that is checked is left out.
pub fn trusting(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    static WARNED: Once = Once::new();
    WARNED.call_once(|| {
        if node_accepts_every_certificate(variable) {
            eprintln!("Warning: {STILL_CHECKED}");
        }
    });
    with_roots(builder, &extra().roots)
}

/// `proxy` is asked for every address a client connects to, also those it is redirected to.
fn through(
    proxy: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
) -> reqwest::ClientBuilder {
    let builder = trusting(reqwest::Client::builder());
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

    const COMPANY: &str = "\
-----BEGIN CERTIFICATE-----
MIIBezCCASGgAwIBAgIUNHpNsFu0GK3I/9iyQwDDwEh+5RowCgYIKoZIzj0EAwIw
EjEQMA4GA1UEAwwHY29tcGFueTAgFw0yNjEyMjkxNjE4MjNaGA8yMTI2MTIwNTE2
MTgyM1owEjEQMA4GA1UEAwwHY29tcGFueTBZMBMGByqGSM49AgEGCCqGSM49AwEH
A0IABM+7mUFDOK+2lcU4qQp9SK6FLRgODNHDBP8sgN9yJph407L7KSzgf8P4ETCD
P8Dv/OMjlynS2446mxOwBZMhIRmjUzBRMB0GA1UdDgQWBBTgFg4aCcpdoUpkDPo0
mW2ugCfpwjAfBgNVHSMEGDAWgBTgFg4aCcpdoUpkDPo0mW2ugCfpwjAPBgNVHRMB
Af8EBTADAQH/MAoGCCqGSM49BAMCA0gAMEUCIQDqTKJFHAzD6lCiEGFLQ1hfZx7H
G7nKpSPU4GY6p5bTCAIgeJumkVJLAf/0WjiXnjC7K3C+t/nOK3A16vB7P1l+hXM=
-----END CERTIFICATE-----
";

    #[test]
    fn reads_the_certificates_between_the_notes() {
        let (extra, unusable) = parse_extra(&format!("# one\n{COMPANY}\n# two\n{COMPANY}"));
        assert_eq!((extra.roots.len(), unusable), (2, 0));
        for nothing in ["", "no certificate"] {
            let (extra, unusable) = parse_extra(nothing);
            assert_eq!((extra.roots.len(), unusable), (0, 0));
        }
    }

    #[test]
    fn a_broken_certificate_leaves_the_others_and_every_client_working() {
        let broken = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
        let cut = "-----BEGIN CERTIFICATE-----\nAAAA\n";
        let (extra, unusable) = parse_extra(&format!("{COMPANY}{broken}{COMPANY}{cut}"));
        assert_eq!((extra.roots.len(), unusable), (2, 2));
        assert!(are_usable(&extra.roots));
    }

    #[test]
    fn only_a_zero_tells_node_to_accept_every_certificate() {
        for (value, accepts) in [
            (Some("0"), true),
            (Some("1"), false),
            (Some("false"), false),
            (Some(""), false),
            (None, false),
        ] {
            let told = node_accepts_every_certificate(|name| {
                assert_eq!(name, "NODE_TLS_REJECT_UNAUTHORIZED");
                value.map(str::to_owned)
            });
            assert_eq!(told, accepts, "{value:?}");
        }
    }

    #[test]
    fn warns_of_a_file_that_cannot_be_read_or_used() {
        for unset in [None, Some(OsStr::new(""))] {
            let (extra, warning) = read_extra(unset);
            assert_eq!((extra.roots.len(), warning), (0, None));
        }
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("company.pem");
        let begins = format!(
            "Ignoring extra certs from `{}`, load failed: ",
            file.display()
        );
        let (extra, warning) = read_extra(Some(file.as_os_str()));
        assert!(warning.unwrap().starts_with(&begins));
        assert!(extra.roots.is_empty());

        // A note in Latin-1.
        let mut text = b"# Soci\xe9t\xe9\n".to_vec();
        text.extend_from_slice(COMPANY.as_bytes());
        std::fs::write(&file, &text).unwrap();
        let (extra, warning) = read_extra(Some(file.as_os_str()));
        assert_eq!((extra.roots.len(), warning), (1, None));

        text.extend_from_slice(b"-----BEGIN CERTIFICATE-----\n");
        std::fs::write(&file, &text).unwrap();
        let (extra, warning) = read_extra(Some(file.as_os_str()));
        assert_eq!(extra.roots.len(), 1);
        assert_eq!(
            warning.unwrap(),
            format!("{begins}1 of its certificates cannot be used")
        );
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
