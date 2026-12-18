#![allow(dead_code)]
//! PDF document navigation, ported from `apps/server/src/preview/PdfDocumentNavigation.ts`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{Value, json};

/// `CDPSession` from `playwright-core`.
pub trait CdpSession: Send + Sync {
    fn send<'a>(
        &'a self,
        method: &'a str,
        params: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>>;
    fn on(&self, event: &str, listener: Box<dyn Fn(Value) + Send + Sync + 'static>);
}

fn is_js_space(ch: char) -> bool {
    matches!(
        ch,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
}

/// `isPdfAssetUrl`: the pathname starts with `/api/assets/` and ends in `.pdf`, case-insensitively.
pub fn is_pdf_asset_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let pathname = parsed.path();
    pathname.starts_with("/api/assets/")
        && pathname
            .get(pathname.len().saturating_sub(4)..)
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case(".pdf"))
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn decode_uri_component(value: &str) -> Result<String, String> {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes.get(index) == Some(&b'%') {
            let high = bytes
                .get(index + 1)
                .and_then(|byte| hex_digit(*byte))
                .ok_or_else(String::new)?;
            let low = bytes
                .get(index + 2)
                .and_then(|byte| hex_digit(*byte))
                .ok_or_else(String::new)?;
            out.push(high * 16 + low);
            index += 3;
        } else if let Some(byte) = bytes.get(index) {
            out.push(*byte);
            index += 1;
        } else {
            break;
        }
    }
    String::from_utf8(out).map_err(|_| String::new())
}

const BASE64_ALPHABET: [u8; 64] = [
    65, 66, 67, 68, 69, 70, 71, 72, 73, 74, 75, 76, 77, 78, 79, 80, 81, 82, 83, 84, 85, 86, 87, 88,
    89, 90, 97, 98, 99, 100, 101, 102, 103, 104, 105, 106, 107, 108, 109, 110, 111, 112, 113, 114,
    115, 116, 117, 118, 119, 120, 121, 122, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 43, 47,
];

fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk.first().copied().unwrap_or(0);
        let second = chunk.get(1).copied();
        let third = chunk.get(2).copied();
        let a = first >> 2;
        let b = ((first & 0x03) << 4) | (second.unwrap_or(0) >> 4);
        out.push(BASE64_ALPHABET.get(a as usize).copied().unwrap_or(b'A') as char);
        out.push(BASE64_ALPHABET.get(b as usize).copied().unwrap_or(b'A') as char);
        if let Some(second) = second {
            let c = ((second & 0x0f) << 2) | (third.unwrap_or(0) >> 6);
            out.push(BASE64_ALPHABET.get(c as usize).copied().unwrap_or(b'A') as char);
        } else {
            out.push('=');
        }
        if let Some(third) = third {
            let d = third & 0x3f;
            out.push(BASE64_ALPHABET.get(d as usize).copied().unwrap_or(b'A') as char);
        } else {
            out.push('=');
        }
    }
    out
}

async fn proceed<C: CdpSession + ?Sized>(cdp: &C, request_id: &str) -> Result<(), String> {
    cdp.send("Fetch.continueRequest", json!({"requestId": request_id}))
        .await
        .map(|_| ())
}

async fn handle_request_paused<C: CdpSession + ?Sized>(
    cdp: &C,
    frame_id: &str,
    event: &Value,
) -> Result<(), String> {
    let request_id = event
        .get("requestId")
        .and_then(Value::as_str)
        .ok_or_else(String::new)?;
    let request = event.get("request").ok_or_else(String::new)?;
    let method = request
        .get("method")
        .and_then(Value::as_str)
        .ok_or_else(String::new)?;
    let url = request
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(String::new)?;
    let event_frame_id = event
        .get("frameId")
        .and_then(Value::as_str)
        .ok_or_else(String::new)?;
    if method != "GET" || event_frame_id != frame_id || !is_pdf_asset_url(url) {
        return proceed(cdp, request_id).await;
    }
    let status = event.get("responseStatusCode").and_then(Value::as_f64);
    if status.is_none() || status.is_some_and(|status| (300.0..400.0).contains(&status)) {
        return proceed(cdp, request_id).await;
    }
    let content_type = event
        .get("responseHeaders")
        .and_then(Value::as_array)
        .and_then(|headers| {
            headers.iter().find_map(|header| {
                let name = header.get("name")?.as_str()?;
                if name.to_lowercase() != "content-type" {
                    return None;
                }
                Some(
                    header
                        .get("value")?
                        .as_str()?
                        .split(';')
                        .next()
                        .unwrap_or("")
                        .trim_matches(is_js_space)
                        .to_lowercase(),
                )
            })
        });
    if status.is_some_and(|status| status < 200.0 || status >= 300.0)
        || content_type.as_deref() != Some("application/pdf")
    {
        // Reach the browser's requestfailed path instead of committing a successful PDF tab.
        cdp.send(
            "Fetch.failRequest",
            json!({"requestId": request_id, "errorReason": "Failed"}),
        )
        .await?;
        return Ok(());
    }
    let parsed = reqwest::Url::parse(url).map_err(|_| String::new())?;
    let last_segment = parsed.path().split('/').next_back().unwrap_or("PDF");
    let decoded = decode_uri_component(last_segment)?;
    let name = escape_html(&decoded);
    let html = [
        "<!doctype html><html><head><title>",
        name.as_str(),
        "</title></head><body><h1>",
        name.as_str(),
        "</h1><p>This PDF is displayed in the connected client.</p></body></html>",
    ]
    .concat();
    let body = base64_encode(html.as_bytes());
    cdp.send(
        "Fetch.fulfillRequest",
        json!({
            "requestId": request_id,
            "responseCode": 200,
            "responseHeaders": [
                {"name": "Content-Type", "value": "text/html; charset=utf-8"},
                {"name": "Cache-Control", "value": "no-store"},
                {"name": "Content-Security-Policy", "value": "default-src 'none'; sandbox"},
                {"name": "X-Content-Type-Options", "value": "nosniff"},
            ],
            "body": body,
        }),
    )
    .await?;
    Ok(())
}

/// `installPdfDocumentNavigation`.
pub async fn install_pdf_document_navigation<C: CdpSession + 'static>(
    cdp: Arc<C>,
) -> Result<(), String> {
    let native_viewer = cdp
        .send(
            "Runtime.evaluate",
            json!({"expression": "navigator.pdfViewerEnabled", "returnByValue": true}),
        )
        .await?;
    if native_viewer
        .pointer("/result/value")
        .and_then(Value::as_bool)
        == Some(true)
    {
        return Ok(());
    }
    let frame_tree = cdp.send("Page.getFrameTree", json!({})).await?;
    let frame_id = frame_tree
        .pointer("/frameTree/frame/id")
        .and_then(Value::as_str)
        .ok_or_else(String::new)?
        .to_owned();
    // The shell cannot open PDFs. Commit a document at the original URL so the
    // client can embed its signed bytes while Back and Forward keep working.
    let cdp_for_events = Arc::clone(&cdp);
    cdp.on(
        "Fetch.requestPaused",
        Box::new(move |event| {
            let cdp = Arc::clone(&cdp_for_events);
            let frame_id = frame_id.clone();
            tokio::spawn(async move {
                let request_id = event
                    .get("requestId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if handle_request_paused(cdp.as_ref(), &frame_id, &event)
                    .await
                    .is_err()
                {
                    let _ = proceed(cdp.as_ref(), &request_id).await;
                }
            });
        }),
    );
    // Only document navigations pause; the client's PDF fetch gets the original bytes.
    cdp.send(
        "Fetch.enable",
        json!({
            "patterns": [
                {
                    "urlPattern": "*/api/assets/*",
                    "resourceType": "Document",
                    "requestStage": "Response",
                }
            ],
        }),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::sync::Mutex;
    use tokio::sync::oneshot;

    struct MockState {
        native_pdf_viewer: bool,
        fail_next_send: bool,
        listener: Option<Box<dyn Fn(Value) + Send + Sync + 'static>>,
        completed: Option<oneshot::Sender<Value>>,
        sent: Vec<(String, Value)>,
    }

    #[derive(Clone)]
    struct MockCdp {
        state: Arc<Mutex<MockState>>,
    }

    impl CdpSession for MockCdp {
        fn send<'a>(
            &'a self,
            method: &'a str,
            params: Value,
        ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>> {
            let method = method.to_owned();
            Box::pin(async move {
                let mut state = self.state.lock().unwrap();
                if state.fail_next_send {
                    state.fail_next_send = false;
                    return Err("Tab closed".to_owned());
                }
                if method == "Runtime.evaluate" {
                    return Ok(json!({"result": {"value": state.native_pdf_viewer}}));
                }
                if method == "Page.getFrameTree" {
                    return Ok(json!({"frameTree": {"frame": {"id": "main"}}}));
                }
                if method == "Fetch.fulfillRequest"
                    || method == "Fetch.continueRequest"
                    || method == "Fetch.failRequest"
                {
                    if let Some(sender) = state.completed.take() {
                        let _ = sender.send(json!({"method": method, "params": params}));
                    }
                }
                state.sent.push((method, params));
                Ok(json!({}))
            })
        }

        fn on(&self, _event: &str, listener: Box<dyn Fn(Value) + Send + Sync + 'static>) {
            self.state.lock().unwrap().listener = Some(listener);
        }
    }

    struct Fixture {
        cdp: MockCdp,
        state: Arc<Mutex<MockState>>,
    }

    fn fixture(native_pdf_viewer: bool) -> Fixture {
        let state = Arc::new(Mutex::new(MockState {
            native_pdf_viewer,
            fail_next_send: false,
            listener: None,
            completed: None,
            sent: Vec::new(),
        }));
        Fixture {
            cdp: MockCdp {
                state: Arc::clone(&state),
            },
            state,
        }
    }

    impl Fixture {
        fn fail_next_send(&self) {
            self.state.lock().unwrap().fail_next_send = true;
        }

        async fn navigate(
            &self,
            url: &str,
            frame_id: &str,
            method: &str,
            status: f64,
            content_type: &str,
        ) -> Value {
            let (sender, receiver) = oneshot::channel();
            let listener = {
                let mut state = self.state.lock().unwrap();
                state.completed = Some(sender);
                state.listener.take().expect("listener installed")
            };
            listener(json!({
                "requestId": "request-1",
                "frameId": frame_id,
                "request": {"url": url, "method": method},
                "responseStatusCode": status,
                "responseHeaders": [{"name": "Content-Type", "value": content_type}],
            }));
            receiver.await.expect("completed")
        }
    }

    fn base64_decode(input: &str) -> Vec<u8> {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = Vec::new();
        let mut buffer: u32 = 0;
        let mut bits = 0;
        for byte in input.bytes() {
            if byte == b'=' {
                break;
            }
            let Some(value) = TABLE.iter().position(|entry| *entry == byte) else {
                continue;
            };
            buffer = (buffer << 6) | value as u32;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push(((buffer >> bits) & 0xff) as u8);
            }
        }
        out
    }

    const SOURCE: &str = "https://environment.test/api/assets/signed-token/files/Study%20guide.PDF";

    #[tokio::test]
    async fn escapes_filenames_in_the_browser_document() {
        let test = fixture(false);
        install_pdf_document_navigation(Arc::new(test.cdp.clone()))
            .await
            .expect("install");
        let result = test
            .navigate(
                "https://environment.test/api/assets/token/%3Cscript%3E.pdf",
                "main",
                "GET",
                200.0,
                "application/pdf",
            )
            .await;
        assert_eq!(result["method"], "Fetch.fulfillRequest");
        let body = base64_decode(result["params"]["body"].as_str().expect("body"));
        let html = String::from_utf8(body).expect("utf8 body");
        assert!(html.contains("<title>&lt;script>.pdf</title>"));
    }

    #[tokio::test]
    async fn resumes_navigation_when_committing_the_document_fails() {
        let test = fixture(false);
        install_pdf_document_navigation(Arc::new(test.cdp.clone()))
            .await
            .expect("install");
        test.fail_next_send();
        let result = test
            .navigate(SOURCE, "main", "GET", 200.0, "application/pdf")
            .await;
        assert_eq!(
            result,
            json!({"method": "Fetch.continueRequest", "params": {"requestId": "request-1"}})
        );
    }
}
