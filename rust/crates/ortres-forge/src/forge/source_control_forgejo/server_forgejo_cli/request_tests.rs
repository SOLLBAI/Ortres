//! `request_fj` over the client that a server runs with.

use pretty_assertions::assert_eq;

use super::*;
use crate::forge::source_control_forgejo::server_forgejo_source_control_provider::unfiltered_pulls_max_age_ms::tests::ProcessHost;
use crate::test_web::{TestWeb, reply, serve};

fn cli() -> ForgejoCli {
    ForgejoCli::make(
        Arc::new(ProcessHost(Box::new(|input| {
            panic!("unexpected process {}", input.command)
        }))),
        ForgejoKeysConfig {
            data_home: None,
            app_data: None,
        },
    )
}

/// `GET user` from a Forgejo that is served below `/git`.
async fn user(web: &TestWeb) -> Result<SourceControlProcessOutput, ForgejoCliError> {
    let base = format!("{}/git", web.origin);
    cli()
        .request_fj("/repo", &base, "made-up", "user", None, None)
        .await
}

#[test]
fn timeout_errors_name_their_duration_and_only_timeouts_get_the_reason() {
    let timed_out = api_timeout_error("/repo", API_REQUEST_TIMEOUT_MS);
    assert_eq!(timed_out.reason.as_deref(), Some("timeout"));
    assert_eq!(
        timed_out.detail,
        "Forgejo API request timed out after 30000ms."
    );
    let timed = api_request_error("/repo", "operation timed out".to_owned());
    assert_eq!(timed.reason.as_deref(), Some("timeout"));
    assert_eq!(timed.detail, "Forgejo API request timed out after 30000ms.");
    let failed = api_request_error("/repo", "connection refused".to_owned());
    assert_eq!(failed.reason, None);
    assert_eq!(failed.detail, "Forgejo API request failed.");
}

#[tokio::test]
async fn follows_no_redirect_out_of_the_api() {
    let elsewhere = serve(|_| reply(200, &[], "{}")).await;
    for location in [
        format!("{}/git/api/v1/user", elsewhere.origin),
        elsewhere.origin.replace("http:", "") + "/git/api/v1/user",
        "/api/v1/user".to_owned(),
        "/git/login".to_owned(),
        "../admin".to_owned(),
        "/git/api/v1/%2e%2e/admin".to_owned(),
        "SAME/git/api/v1/../../login".to_owned(),
        "SAME/git/api/v1/%2e%2e/%2e%2e/login".to_owned(),
        "WITH_USER/git/api/v1/user".to_owned(),
    ] {
        let sent = location.clone();
        let web = serve(move |request| {
            let same = format!("http://{}", request.headers["host"]);
            let with_user = same.replace("http://", "http://ada:pw@");
            let location = sent.replace("SAME", &same).replace("WITH_USER", &with_user);
            reply(307, &[("location", location.as_str())], "")
        })
        .await;
        let error = user(&web).await.unwrap_err();
        assert_eq!(error.http_status, Some(307), "{location}");
        assert_eq!(web.requests().len(), 1, "{location}");
    }
    assert!(elsewhere.requests().is_empty());
}

#[tokio::test]
async fn sends_the_same_request_again_within_the_api() {
    let web = serve(|request| match request.path.as_str() {
        "/git/api/v1/repos/old/name/issues" => reply(
            301,
            &[("location", "/git/api/v1/repos/new/name/issues")],
            "",
        ),
        "/git/api/v1/repos/new/name/issues" => reply(308, &[("location", "pulls?draft=1")], ""),
        _ => reply(201, &[], "{\"id\":1}"),
    })
    .await;
    let base = format!("{}/git", web.origin);
    let path = "repos/old/name/issues";
    let body = "{\"title\":\"One\"}";
    let output = cli()
        .request_fj("/repo", &base, "made-up", path, Some("POST"), Some(body))
        .await
        .unwrap();
    assert_eq!(output.stdout, "{\"id\":1}");
    let requests = web.requests();
    let paths: Vec<&str> = requests.iter().map(|sent| sent.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "/git/api/v1/repos/old/name/issues",
            "/git/api/v1/repos/new/name/issues",
            "/git/api/v1/repos/new/name/pulls?draft=1",
        ]
    );
    for sent in &requests {
        assert_eq!((sent.method.as_str(), sent.body.as_str()), ("POST", body));
        assert_eq!(sent.headers["authorization"], "token made-up");
        assert_eq!(sent.headers["content-type"], "application/json");
    }
}

#[tokio::test]
async fn gives_up_on_a_redirect_loop() {
    let web = serve(|request| reply(302, &[("location", request.path.as_str())], "")).await;
    let error = user(&web).await.unwrap_err();
    assert_eq!(error.http_status, Some(302));
    assert_eq!(web.requests().len(), 6);
}

#[tokio::test]
async fn an_empty_location_is_no_redirect() {
    let web = serve(|_| reply(302, &[("location", "")], "")).await;
    let error = user(&web).await.unwrap_err();
    assert_eq!(error.http_status, Some(302));
    assert_eq!(web.requests().len(), 1);
}

#[tokio::test]
async fn refuses_a_body_over_the_limit() {
    let fits = serve(|_| reply(200, &[], &"a".repeat(MAX_RESPONSE_BYTES))).await;
    assert_eq!(user(&fits).await.unwrap().stdout.len(), MAX_RESPONSE_BYTES);
    for status in [200, 500] {
        let web = serve(move |_| reply(status, &[], &"a".repeat(MAX_RESPONSE_BYTES + 1))).await;
        let error = user(&web).await.unwrap_err();
        assert_eq!(error.reason.as_deref(), Some("invalid-response"));
        assert_eq!(
            error.detail,
            "Forgejo returned an oversized or invalid response."
        );
    }
}
