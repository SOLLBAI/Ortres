//! Port of `packages/source-control-github/src/server/GitHubHttpClient.ts`.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::Arc;

use ortres_shared::js_text::js_trim;
use reqwest::{Method, Url};

use super::server_git_hub_credentials::{GH_PROCESS_CONCURRENCY, ProcessRun};
use super::server_git_hub_rest::HttpClient;
use crate::server_source_control_host::SourceControlProcessInput;

/// The `HttpClient`s gh's configuration leaves GitHub's readers with.
pub struct GitHubHttp {
    /// Follows redirects; what REST and GraphQL send through.
    pub api: HttpClient,
    /// Follows none, so that media fetch decides where its token goes.
    pub media: HttpClient,
}

/// `layer`: the fallbacks, unless gh is configured to reach GitHub through a Unix socket. `run`
/// is the host's `process.run`.
pub async fn layer(api: HttpClient, media: HttpClient, run: ProcessRun, cwd: String) -> GitHubHttp {
    let env = HashMap::from([
        ("GH_DEBUG".to_string(), Some(String::new())),
        ("GH_PROMPT_DISABLED".to_string(), Some("1".to_string())),
    ]);
    let socket_path = run(SourceControlProcessInput {
        operation: "GitHubHttpClient.config".to_string(),
        command: "gh".to_string(),
        args: ["config", "get", "http_unix_socket"]
            .map(str::to_string)
            .to_vec(),
        cwd,
        spawn_cwd: None,
        stdin: None,
        on_stdout_chunk: None,
        env: Some(env),
        allow_non_zero_exit: None,
        timeout_ms: Some(10_000),
        max_output_bytes: None,
        output_mode: None,
        append_truncation_marker: None,
        classify_failure: None,
        concurrency: Some((
            GH_PROCESS_CONCURRENCY.0.to_string(),
            GH_PROCESS_CONCURRENCY.1,
        )),
        not_found_detail: None,
    })
    .await
    .map(|output| js_trim(&output.stdout).to_string())
    .unwrap_or_default();
    if socket_path.is_empty() {
        return GitHubHttp { api, media };
    }
    let socket = plain_http(socket_transport(&socket_path));
    GitHubHttp {
        api: following_redirects(Arc::clone(&socket)),
        media: socket,
    }
}

#[cfg(unix)]
fn socket_transport(socket_path: &str) -> HttpClient {
    let client = reqwest::Client::builder()
        .unix_socket(socket_path)
        .redirect(reqwest::redirect::Policy::none())
        .pool_max_idle_per_host(0)
        .http1_only()
        .build();
    match client {
        Ok(client) => super::server_git_hub_rest::reqwest_http(client),
        Err(error) => {
            let error = error.without_url().to_string();
            Arc::new(move |_| Box::pin(std::future::ready(Err(error.clone()))))
        }
    }
}

/// Node takes a Windows `socketPath` for a named pipe, so there gh's socket never connects either.
/// Failing keeps a request that was meant for the socket off the network.
#[cfg(not(unix))]
fn socket_transport(_socket_path: &str) -> HttpClient {
    Arc::new(|_| {
        Box::pin(std::future::ready(Err(
            "gh's http_unix_socket is not available on this platform".to_string(),
        )))
    })
}

fn url_host(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    }
}

/// gh sends plain HTTP over the socket while preserving the API authority.
fn plain_http(client: HttpClient) -> HttpClient {
    Arc::new(move |mut request| {
        let client = Arc::clone(&client);
        Box::pin(async move {
            let mut url = Url::parse(&request.url).map_err(|_| "Invalid URL")?;
            let host = url_host(&url);
            url.set_scheme("http").map_err(|()| "Invalid URL")?;
            request.url = url.to_string();
            request.headers.retain(|(name, _)| name != "host");
            request.headers.push(("host".to_string(), host));
            client(request).await
        })
    })
}

fn following_redirects(client: HttpClient) -> HttpClient {
    Arc::new(move |mut request| {
        let client = Arc::clone(&client);
        Box::pin(async move {
            let mut original_url = Url::parse(&request.url).map_err(|_| "Invalid URL")?;
            let mut redirects = 0;
            loop {
                request.url = original_url.to_string();
                let response = client(request.clone()).await?;
                let location = response
                    .headers
                    .get("location")
                    .filter(|location| !location.is_empty());
                let Some(location) = location else {
                    return Ok(response);
                };
                if !matches!(response.status, 301 | 302 | 303 | 307 | 308) || redirects >= 10 {
                    return Ok(response);
                }
                let destination = original_url.join(location).map_err(|_| "Invalid URL")?;
                if destination.origin() != original_url.origin() {
                    if request.body.is_some() {
                        return Ok(response);
                    }
                    request.headers.retain(|(name, _)| {
                        !matches!(
                            name.as_str(),
                            "authorization" | "proxy-authorization" | "cookie"
                        )
                    });
                }
                let becomes_get = match response.status {
                    301 | 302 => request.method == Method::POST,
                    303 => request.method != Method::GET && request.method != Method::HEAD,
                    _ => false,
                };
                if becomes_get {
                    request.method = Method::GET;
                    request.body = None;
                    request.headers.retain(|(name, _)| {
                        !matches!(name.as_str(), "content-type" | "content-length")
                    });
                }
                original_url = destination;
                redirects += 1;
            }
        })
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use futures::StreamExt;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::super::server_git_hub_rest::{HttpRequest, HttpResponse};
    use super::*;
    use crate::server_source_control_host::SourceControlProcessOutput;

    /// The socket's client as REST and GraphQL get it.
    fn over_plain_http(client: HttpClient) -> HttpClient {
        following_redirects(plain_http(client))
    }

    type Seen = Arc<Mutex<Vec<HttpRequest>>>;

    fn response(status: u16, location: Option<&str>) -> HttpResponse {
        HttpResponse {
            status,
            headers: location
                .map(|location| ("location".to_string(), location.to_string()))
                .into_iter()
                .collect(),
            body: futures::stream::empty().boxed(),
        }
    }

    /// Answers each request with the next entry, then with 200.
    fn client(answers: &[(u16, Option<&str>)]) -> (HttpClient, Seen) {
        let seen: Seen = Arc::default();
        let recorded = Arc::clone(&seen);
        let answers: Vec<(u16, Option<String>)> = answers
            .iter()
            .map(|(status, location)| (*status, location.map(str::to_string)))
            .collect();
        let http: HttpClient = Arc::new(move |request| {
            let mut recorded = recorded.lock().unwrap();
            let answer = match answers.get(recorded.len()) {
                Some((status, location)) => response(*status, location.as_deref()),
                None => response(200, None),
            };
            recorded.push(request);
            Box::pin(std::future::ready(Ok(answer)))
        });
        (http, seen)
    }

    fn request(method: Method, url: &str, body: Option<&str>) -> HttpRequest {
        HttpRequest {
            method,
            url: url.to_string(),
            headers: [
                ("authorization", "token a"),
                ("proxy-authorization", "token b"),
                ("cookie", "c"),
                ("content-type", "application/json"),
                ("accept", "d"),
            ]
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .to_vec(),
            body: body.map(|body| body.as_bytes().to_vec()),
        }
    }

    fn names(request: &HttpRequest) -> Vec<&str> {
        request
            .headers
            .iter()
            .map(|(name, _)| name.as_str())
            .collect()
    }

    fn host(request: &HttpRequest) -> Option<&str> {
        request
            .headers
            .iter()
            .find(|(name, _)| name == "host")
            .map(|(_, value)| value.as_str())
    }

    fn gh(answer: Result<&str, serde_json::Value>) -> ProcessRun {
        let answer = answer.map(|stdout| SourceControlProcessOutput {
            exit_code: json!(0),
            stdout: stdout.to_string(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_invalid_utf8: None,
            stderr_invalid_utf8: None,
        });
        Arc::new(move |input| {
            assert_eq!(input.operation, "GitHubHttpClient.config");
            assert_eq!(input.command, "gh");
            assert_eq!(input.args, ["config", "get", "http_unix_socket"]);
            assert_eq!(input.cwd, "/work");
            assert_eq!(input.timeout_ms, Some(10_000));
            assert_eq!(input.concurrency, Some(("gh".to_string(), 4)));
            assert_eq!(
                input.env,
                Some(HashMap::from([
                    ("GH_DEBUG".to_string(), Some(String::new())),
                    ("GH_PROMPT_DISABLED".to_string(), Some("1".to_string())),
                ]))
            );
            Box::pin(std::future::ready(answer.clone()))
        })
    }

    #[tokio::test]
    async fn keeps_the_fallback_without_a_configured_socket() {
        for run in [
            gh(Ok(" \n")),
            gh(Err(json!({ "_tag": "VcsProcessExitError" }))),
        ] {
            let (fallback, seen) = client(&[]);
            let http = layer(Arc::clone(&fallback), fallback, run, "/work".to_string()).await;
            for http in [http.api, http.media] {
                http(request(Method::GET, "https://api.github.com/user", None))
                    .await
                    .unwrap();
            }
            let seen = seen.lock().unwrap();
            assert_eq!(seen.len(), 2);
            assert_eq!(seen[0].url, "https://api.github.com/user");
        }
    }

    #[tokio::test]
    async fn never_sends_through_the_fallback_when_a_socket_is_configured() {
        let folder = tempfile::tempdir().unwrap();
        let missing = folder.path().join("missing.sock");
        let (fallback, seen) = client(&[]);
        let run = gh(Ok(missing.to_str().unwrap()));
        let http = layer(Arc::clone(&fallback), fallback, run, "/work".to_string()).await;
        for http in [http.api, http.media] {
            assert!(
                http(request(Method::GET, "https://api.github.com/user", None))
                    .await
                    .is_err()
            );
        }
        assert!(seen.lock().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn sends_plain_http_over_the_configured_socket() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("gh.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(stream.read_u8().await.unwrap());
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nhi")
                .await
                .unwrap();
            String::from_utf8(head).unwrap()
        });
        let (fallback, _) = client(&[]);
        let run = gh(Ok(path.to_str().unwrap()));
        let http = layer(Arc::clone(&fallback), fallback, run, "/work".to_string())
            .await
            .api;
        let mut answer = (http)(request(Method::GET, "https://api.github.com/user", None))
            .await
            .unwrap();
        assert_eq!(answer.status, 200);
        assert_eq!(answer.body.next().await, Some(Ok(b"hi".to_vec())));
        let head = server.await.unwrap();
        assert!(head.starts_with("GET /user HTTP/1.1\r\n"), "{head}");
        assert!(head.contains("host: api.github.com\r\n"), "{head}");
    }

    #[tokio::test]
    async fn keeps_the_authority_and_credentials_on_a_same_origin_redirect() {
        let (http, seen) = client(&[(307, Some("/api/v3/next"))]);
        let answer = over_plain_http(http)(request(
            Method::POST,
            "https://ghe.corp:8443/api/v3/user",
            Some("{}"),
        ))
        .await
        .unwrap();
        assert_eq!(answer.status, 200);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].url, "http://ghe.corp:8443/api/v3/user");
        assert_eq!(seen[1].url, "http://ghe.corp:8443/api/v3/next");
        assert_eq!(host(&seen[1]), Some("ghe.corp:8443"));
        assert_eq!(seen[1].method, Method::POST);
        assert_eq!(seen[1].body.as_deref(), Some(b"{}".as_slice()));
        assert!(names(&seen[1]).contains(&"authorization"));
    }

    #[tokio::test]
    async fn the_media_client_hands_a_redirect_back() {
        let (http, seen) = client(&[(302, Some("/y"))]);
        let answer = plain_http(http)(request(Method::GET, "https://api.github.com/x", None))
            .await
            .unwrap();
        assert_eq!(answer.status, 302);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].url, "http://api.github.com/x");
        assert_eq!(host(&seen[0]), Some("api.github.com"));
    }

    #[tokio::test]
    async fn drops_credentials_on_a_redirect_to_another_origin() {
        let (http, seen) = client(&[(302, Some("https://codeload.github.com/x"))]);
        over_plain_http(http)(request(Method::GET, "https://api.github.com/x", None))
            .await
            .unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(host(&seen[1]), Some("codeload.github.com"));
        assert_eq!(names(&seen[1]), ["content-type", "accept", "host"]);
    }

    #[tokio::test]
    async fn returns_a_redirect_that_would_send_a_body_to_another_origin() {
        let (http, seen) = client(&[(307, Some("https://evil.example/x"))]);
        let answer = over_plain_http(http)(request(
            Method::POST,
            "https://api.github.com/x",
            Some("{}"),
        ))
        .await
        .unwrap();
        assert_eq!(answer.status, 307);
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn turns_a_redirected_write_into_a_bodyless_get() {
        for (status, method, expected) in [
            (301, Method::POST, Method::GET),
            (302, Method::POST, Method::GET),
            (303, Method::PUT, Method::GET),
            (303, Method::HEAD, Method::HEAD),
            (301, Method::PATCH, Method::PATCH),
            (308, Method::POST, Method::POST),
        ] {
            let (http, seen) = client(&[(status, Some("/y"))]);
            over_plain_http(http)(request(
                method.clone(),
                "https://api.github.com/x",
                Some("{}"),
            ))
            .await
            .unwrap();
            let seen = seen.lock().unwrap();
            let rewritten = method != expected;
            assert_eq!(seen[1].method, expected, "{status} {method}");
            assert_eq!(seen[1].body.is_none(), rewritten, "{status} {method}");
            assert_eq!(
                !names(&seen[1]).contains(&"content-type"),
                rewritten,
                "{status} {method}"
            );
        }
    }

    #[tokio::test]
    async fn returns_a_response_that_names_no_redirect() {
        for answer in [(302, None), (302, Some("")), (200, Some("/y"))] {
            let (http, seen) = client(&[answer]);
            let got = over_plain_http(http)(request(Method::GET, "https://api.github.com/x", None))
                .await
                .unwrap();
            assert_eq!(got.status, answer.0);
            assert_eq!(seen.lock().unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn stops_after_ten_redirects() {
        let (http, seen) = client(&[(302, Some("/again")); 20]);
        let answer = over_plain_http(http)(request(Method::GET, "https://api.github.com/x", None))
            .await
            .unwrap();
        assert_eq!(answer.status, 302);
        assert_eq!(seen.lock().unwrap().len(), 11);
    }

    #[cfg(unix)]
    mod over_a_socket {
        use std::sync::Arc;

        use pretty_assertions::assert_eq;
        use serde_json::Value;
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        use tokio::net::UnixListener;

        use super::*;
        use crate::forge::source_control_core::server_source_control_rate_limit;
        use crate::forge::source_control_github::server_git_hub_app_sign_in::{
            Dependencies, GitHubAppSignIn,
        };
        use crate::forge::source_control_github::server_git_hub_credentials::{
            BoxFuture, GitHubCredentials, HostSettings,
        };
        use crate::forge::source_control_github::server_git_hub_graph_ql_client::{
            GitHubGraphQlClient, GitHubGraphQlTarget, GraphQlRequest,
        };
        use crate::forge::source_control_github::server_git_hub_quota;
        use crate::forge::source_control_github::server_git_hub_request_policy::{
            GitHubApiError, GitHubRequestContext, GitHubRequestPolicy,
        };
        use crate::forge::source_control_github::server_git_hub_rest::{
            GitHubRest, GitHubRestInput,
        };

        struct NoSettings;

        impl HostSettings for NoSettings {
            fn get(&self) -> BoxFuture<'_, Result<Value, Value>> {
                Box::pin(async { Ok(json!({})) })
            }
            fn get_with_secrets(&self, _kind: String) -> BoxFuture<'_, Result<Value, Value>> {
                self.get()
            }
            fn update(&self, _patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
                self.get()
            }
        }

        #[derive(Clone)]
        struct Received {
            method: String,
            path: String,
            headers: HashMap<String, String>,
            body: String,
        }

        type Log = Arc<Mutex<Vec<Received>>>;

        fn reply(path: &str) -> (u16, Option<&'static str>) {
            match path {
                "/renamed-user" => (301, Some("user?per_page=1")),
                "/cross-host" => (301, Some("https://redirect.acme.test:8443/user")),
                "/loop" => (301, Some("/loop")),
                "/post-303" => (303, Some("/user")),
                "/post-307" => (307, Some("/user")),
                "/cross-post-307" => (307, Some("https://redirect.acme.test:8443/user")),
                "/cross-post-308" => (308, Some("https://redirect.acme.test:8443/user")),
                _ => (200, None),
            }
        }

        fn serve(listener: UnixListener, log: Log) {
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let log = Arc::clone(&log);
                    tokio::spawn(async move {
                        let mut stream = BufReader::new(stream);
                        let mut line = String::new();
                        stream.read_line(&mut line).await.unwrap();
                        let mut parts = line.split(' ').map(str::to_string);
                        let method = parts.next().unwrap();
                        let path = parts.next().unwrap();
                        let mut headers = HashMap::new();
                        loop {
                            let mut header = String::new();
                            stream.read_line(&mut header).await.unwrap();
                            let Some((name, value)) = header.trim_end().split_once(": ") else {
                                break;
                            };
                            headers.insert(name.to_string(), value.to_string());
                        }
                        let length = headers
                            .get("content-length")
                            .map_or(0, |length| length.parse().unwrap());
                        let mut body = vec![0; length];
                        stream.read_exact(&mut body).await.unwrap();
                        let (status, location) = reply(&path);
                        let answer = if path.ends_with("graphql") {
                            r#"{"data":{"repository":{"pullRequest":{"additions":3}}}}"#
                        } else {
                            r#"{"login":"proxy-user"}"#
                        };
                        let location = location
                            .map(|location| format!("location: {location}\r\n"))
                            .unwrap_or_default();
                        log.lock().unwrap().push(Received {
                            method,
                            path,
                            headers,
                            body: String::from_utf8(body).unwrap(),
                        });
                        let response = format!(
                            "HTTP/1.1 {status} Status\r\n{location}\
                             content-type: application/json\r\n\
                             content-length: {}\r\nconnection: close\r\n\r\n{answer}",
                            answer.len()
                        );
                        stream.write_all(response.as_bytes()).await.unwrap();
                    });
                }
            });
        }

        fn last(log: &Log) -> Received {
            log.lock().unwrap().last().cloned().unwrap()
        }

        fn read(host: &str, path: &str) -> GitHubRestInput {
            GitHubRestInput {
                host: host.to_string(),
                operation: "user".to_string(),
                path: path.to_string(),
                ..GitHubRestInput::default()
            }
        }

        // TS: GitHubRest.test.ts, the gh `http_unix_socket` case.
        #[tokio::test]
        async fn rest_and_graphql_reach_github_through_ghs_socket() {
            let folder = tempfile::tempdir().unwrap();
            let path = folder.path().join("api.sock");
            let log = Log::default();
            serve(UnixListener::bind(&path).unwrap(), Arc::clone(&log));
            let socket = format!("{}\n", path.to_str().unwrap());
            let gh: ProcessRun = Arc::new(move |input| {
                let stdout = if input.args[0] == "config" {
                    socket.clone()
                } else {
                    "placeholder\n".to_string()
                };
                Box::pin(async move {
                    Ok(SourceControlProcessOutput {
                        exit_code: json!(0),
                        stdout,
                        stderr: String::new(),
                        stdout_truncated: false,
                        stderr_truncated: false,
                        stdout_invalid_utf8: None,
                        stderr_invalid_utf8: None,
                    })
                })
            });
            let (fallback, direct) = client(&[]);
            let http = layer(
                Arc::clone(&fallback),
                fallback,
                Arc::clone(&gh),
                "/work".to_string(),
            )
            .await;
            let sign_in = GitHubAppSignIn::make(Dependencies {
                settings: Arc::new(NoSettings),
                http_client: Arc::new(|_| Box::pin(async { Err("no network".to_string()) })),
                client_id: None,
                now: Arc::new(|| 0.0),
                sleep: Arc::new(|_| Box::pin(async {})),
            });
            let policy = Arc::new(GitHubRequestPolicy::make(
                Arc::new(GitHubCredentials::make(
                    Arc::new(NoSettings),
                    gh,
                    HashMap::new(),
                    "/work".to_string(),
                )),
                Arc::new(sign_in),
                Arc::new(server_git_hub_quota::layer()),
                Arc::new(server_source_control_rate_limit::make()),
            ));
            let rest = GitHubRest::make(Arc::clone(&http.api), Arc::clone(&policy));
            let graphql = GitHubGraphQlClient::layer(Arc::clone(&http.api), policy);
            let context = GitHubRequestContext::default();

            for (host, api_host, root, graphql_path) in [
                ("github.com", "api.github.com", "", "/graphql"),
                (
                    "git.acme.test:8443",
                    "git.acme.test:8443",
                    "/api/v3",
                    "/api/graphql",
                ),
            ] {
                let answer = rest
                    .rest(&context, read(host, "user?per_page=1"))
                    .await
                    .unwrap();
                assert_eq!(answer.body, r#"{"login":"proxy-user"}"#);
                let rest_request = last(&log);
                let answer = graphql
                    .execute(
                        &context,
                        &GitHubGraphQlTarget {
                            host: host.to_string(),
                            operation: "stats".to_string(),
                            ..GitHubGraphQlTarget::default()
                        },
                        &GraphQlRequest {
                            query: "query Stats { viewer { login } }".to_string(),
                            operation_name: "Stats".to_string(),
                            variables: json!({ "owner": "acme", "name": "web", "number": 7 }),
                        },
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    answer.data,
                    Some(json!({ "repository": { "pullRequest": { "additions": 3 } } }))
                );
                let graphql_request = last(&log);
                assert_eq!(rest_request.method, "GET");
                assert_eq!(rest_request.path, format!("{root}/user?per_page=1"));
                assert_eq!(graphql_request.method, "POST");
                assert_eq!(graphql_request.path, graphql_path);
                for request in [&rest_request, &graphql_request] {
                    for (name, value) in [
                        ("host", api_host),
                        ("authorization", "Bearer placeholder"),
                        ("user-agent", "t3code"),
                        ("x-github-api-version", "2022-11-28"),
                    ] {
                        assert_eq!(request.headers[name], value, "{name}");
                    }
                }
                let body: Value = serde_json::from_str(&graphql_request.body).unwrap();
                assert_eq!(
                    body["variables"],
                    json!({ "owner": "acme", "name": "web", "number": 7 })
                );
            }

            rest.rest(&context, read("github.com", "renamed-user"))
                .await
                .unwrap();
            assert_eq!(last(&log).path, "/user?per_page=1");
            assert_eq!(last(&log).headers["host"], "api.github.com");
            assert_eq!(last(&log).headers["authorization"], "Bearer placeholder");
            rest.rest(&context, read("github.com", "cross-host"))
                .await
                .unwrap();
            assert_eq!(last(&log).headers["host"], "redirect.acme.test:8443");
            assert_eq!(last(&log).headers.get("authorization"), None);
            let error = rest.rest(&context, read("github.com", "loop")).await;
            assert!(matches!(error, Err(GitHubApiError::Response(_))));
            let loops = log
                .lock()
                .unwrap()
                .iter()
                .filter(|request| request.path == "/loop")
                .count();
            assert_eq!(loops, 11);

            let query = r#"{"query":"query { viewer { login } }"}"#;
            for (status, method, body) in [(303, "GET", ""), (307, "POST", query)] {
                let url = format!("https://api.github.com/post-{status}");
                (http.api)(request(Method::POST, &url, Some(query)))
                    .await
                    .unwrap();
                let last = last(&log);
                assert_eq!(
                    (last.method.as_str(), last.path.as_str(), last.body.as_str()),
                    (method, "/user", body)
                );
            }
            for status in [307, 308] {
                let before = log.lock().unwrap().len();
                let url = format!("https://api.github.com/cross-post-{status}");
                let answer = (http.api)(request(Method::POST, &url, Some(query)))
                    .await
                    .unwrap();
                assert_eq!(answer.status, status);
                assert_eq!(log.lock().unwrap().len(), before + 1);
                assert_eq!(last(&log).headers["host"], "api.github.com");
            }

            let before = log.lock().unwrap().len();
            let answer = (http.media)(request(Method::GET, "https://github.com/cross-host", None))
                .await
                .unwrap();
            assert_eq!(answer.status, 301);
            assert_eq!(log.lock().unwrap().len(), before + 1);
            assert!(direct.lock().unwrap().is_empty());
        }
    }
}
