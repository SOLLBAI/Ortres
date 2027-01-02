use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;
use crate::html_render::headless_chrome::HtmlRenderBrowserError;
use crate::html_render::own_browser::OwnBrowser;
use crate::html_render::tests::{FakeChrome, Home};
use crate::mcp::thread_access::tests::{Threads, live_thread_shell};
use crate::mcp::toolkits::tasks::handlers::tests::{failure_code, scope, success};
use crate::preview::preview_browser::{PreviewBrowserError, PreviewBrowserUnsupportedError};
use crate::preview::preview_browser_host::{PreviewBrowserHostError, PreviewBrowserRootError};

fn object(arguments: Value) -> Map<String, Value> {
    arguments.as_object().unwrap().clone()
}

fn threads(runtime_mode: &str) -> Threads {
    let mut shell = live_thread_shell("thread:tasks");
    shell["runtimeMode"] = json!(runtime_mode);
    Threads::of([shell])
}

async fn previewed(mode: &str, chrome: FakeChrome, arguments: Value) -> ToolOutcome {
    let home = Home::new();
    let html = Arc::new(home.render(Arc::new(chrome), true));
    preview(&scope(), &object(arguments), &threads(mode), &html).await
}

async fn rendered(home: &Home, mode: &str, arguments: Value) -> ToolOutcome {
    let html = Arc::new(home.render(Arc::default(), false));
    let arguments = object(arguments);
    render(&scope(), &arguments, &threads(mode), &home.records, &html).await
}

fn error_text(outcome: ToolOutcome) -> String {
    match outcome {
        ToolOutcome::ContentError {
            content,
            structured,
        } => {
            let message = content[0]["text"].as_str().unwrap().to_owned();
            let error = json!({
                "_tag": "OrchestratorMcpFailure",
                "operation": "preview",
                "failureCount": 1,
                "message": message,
            });
            assert_eq!(structured, json!({ "error": error }));
            message
        }
        _ => panic!("expected an error"),
    }
}

fn code_of(outcome: ToolOutcome) -> Option<String> {
    failure_code(outcome).map(|(code, _)| code)
}

#[tokio::test]
async fn refuses_a_preview_of_a_path_from_a_supervised_thread() {
    let outcome = previewed(
        "approval-required",
        FakeChrome::default(),
        json!({ "path": "/tmp/page.html" }),
    )
    .await;
    assert_eq!(
        error_text(outcome),
        "Pass html instead of path: only full-access threads may pass a path."
    );
}

#[tokio::test]
async fn refuses_a_render_of_a_path_from_a_supervised_thread() {
    let home = Home::new();
    let outcome = rendered(
        &home,
        "approval-required",
        json!({ "path": "/tmp/page.html", "title": "X", "height": 200 }),
    )
    .await;
    assert_eq!(code_of(outcome).as_deref(), Some("capability_denied"));
    assert!(home.stored().is_empty());
}

#[tokio::test]
async fn answers_a_preview_with_the_image_beside_what_describes_it() {
    let arguments = json!({ "html": "<p>x</p>", "width": 100 });
    let outcome = previewed("approval-required", FakeChrome::default(), arguments).await;
    let ToolOutcome::Content {
        content,
        structured,
    } = outcome
    else {
        panic!("expected content");
    };
    assert_eq!(
        structured.to_string(),
        r#"{"width":240,"contentHeight":900,"capturedHeight":900,"consoleMessages":[{"level":"log","text":"ready"}],"screenshot":{"mimeType":"image/png","width":240,"height":900}}"#
    );
    assert_eq!(content[0]["text"], structured.to_string());
    assert_eq!(
        content[1],
        json!({ "type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png" })
    );
}

#[tokio::test]
async fn leaves_a_browser_that_said_why_it_stopped_to_node() {
    let failure = |output: Option<&str>| FakeChrome {
        failure: Some(HtmlRenderBrowserError {
            reason: "the browser exited unexpectedly".to_owned(),
            cause: None,
            output: output.map(str::to_owned),
            exit_code: Some(1),
            signal: None,
        }),
        ..FakeChrome::default()
    };
    let page = json!({ "html": "<p>x</p>" });
    let outcome = previewed(
        "full-access",
        failure(Some("No usable sandbox")),
        page.clone(),
    )
    .await;
    assert!(matches!(outcome, ToolOutcome::DeferredTool));
    let outcome = previewed("full-access", failure(None), page).await;
    assert_eq!(
        error_text(outcome),
        "Headless Chrome could not render the page: the browser exited unexpectedly (exit code 1)."
    );
}

#[tokio::test]
async fn without_node_words_what_the_browser_lacks() {
    let lacks_sandbox = || FakeChrome {
        failure: Some(HtmlRenderBrowserError {
            output: Some("No usable sandbox".to_owned()),
            exit_code: Some(1),
            ..HtmlRenderBrowserError::new("the browser exited unexpectedly")
        }),
        ..FakeChrome::default()
    };
    let of_host = PreviewBrowserHostError::Root(PreviewBrowserRootError);
    let as_it_stopped = "Headless Chrome could not render the page: the browser exited unexpectedly (exit code 1). Chrome said: No usable sandbox";
    for (diagnosis, expected) in [
        (Some(of_host.clone()), of_host.message()),
        (None, as_it_stopped.to_owned()),
    ] {
        let home = Home::new();
        let own_browser = OwnBrowser {
            executable: Arc::new(|| async { Ok("chrome-headless-shell".to_owned()) }.boxed()),
            diagnose: Arc::new(move |failure| {
                assert_eq!(failure.executable, "chrome-headless-shell");
                assert_eq!(failure.output, "No usable sandbox");
                let diagnosis = diagnosis.clone();
                async move { diagnosis }.boxed()
            }),
        };
        let html = Arc::new(home.render_alone(lacks_sandbox(), own_browser));
        let arguments = object(json!({ "html": "<p>x</p>" }));
        let outcome = preview(&scope(), &arguments, &threads("full-access"), &html).await;
        assert_eq!(error_text(outcome), expected);
    }
}

#[tokio::test]
async fn without_node_says_when_there_is_no_browser_for_the_host() {
    let home = Home::new();
    let own_browser = OwnBrowser {
        executable: Arc::new(|| {
            let unsupported = PreviewBrowserUnsupportedError {
                platform: "freebsd".to_owned(),
                arch: "x64".to_owned(),
            };
            async { Err(PreviewBrowserError::Unsupported(unsupported)) }.boxed()
        }),
        diagnose: Arc::new(|_| async { None }.boxed()),
    };
    let html = Arc::new(home.render_alone(FakeChrome::default(), own_browser));
    let arguments = object(json!({ "html": "<p>x</p>" }));
    let outcome = preview(&scope(), &arguments, &threads("full-access"), &html).await;
    assert_eq!(
        error_text(outcome),
        "T3's headless browser is not available on freebsd-x64: Chrome for Testing has no headless shell for it."
    );
}

#[tokio::test]
async fn publishes_and_answers_with_the_reference() {
    let home = Home::new();
    let outcome = rendered(
        &home,
        "approval-required",
        json!({ "html": "<p>x</p>", "title": "Chart", "height": 10 }),
    )
    .await;
    let answer = success(outcome);
    assert_eq!(answer["htmlRender"]["title"], "Chart");
    assert_eq!(answer["htmlRender"]["height"].to_string(), "80");
    assert_eq!(home.stored().len(), 1);
}

#[tokio::test]
async fn asks_for_exactly_one_of_html_or_path() {
    let home = Home::new();
    for arguments in [
        json!({ "title": "X", "height": 1 }),
        json!({ "html": "a", "path": "/a.html", "title": "X", "height": 1 }),
    ] {
        let outcome = rendered(&home, "full-access", arguments).await;
        assert_eq!(code_of(outcome).as_deref(), Some("invalid_request"));
    }
}

#[tokio::test]
async fn leaves_what_node_would_refuse_to_node() {
    let home = Home::new();
    for arguments in [
        json!({ "html": "", "title": "X", "height": 1 }),
        json!({ "html": "a", "title": "", "height": 1 }),
        json!({ "html": "a", "title": "x".repeat(201), "height": 1 }),
        json!({ "html": "a", "title": "X", "height": 1.5 }),
        json!({ "html": "a", "title": "X" }),
        json!({ "html": null, "title": "X", "height": 1 }),
        json!({ "html": "a", "title": "X", "height": 1, "environmentId": "other" }),
    ] {
        let outcome = rendered(&home, "full-access", arguments).await;
        assert!(matches!(outcome, ToolOutcome::DeferredTool));
    }
    for arguments in [
        json!({ "html": "a", "appearance": "auto" }),
        json!({ "html": "a", "width": "400" }),
    ] {
        let outcome = previewed("full-access", FakeChrome::default(), arguments).await;
        assert!(matches!(outcome, ToolOutcome::DeferredTool));
    }
    assert!(home.stored().is_empty());
}
