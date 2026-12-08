//! Minimal Server-Sent Events decoder over a `reqwest` byte stream.

use futures::StreamExt;

pub struct SseEvent {
    #[allow(dead_code)]
    pub event: Option<String>,
    pub data: String,
}

/// Feed every complete SSE event of `resp` to `on_event`. Returning `false`
/// from the callback stops reading.
pub async fn for_each_event(
    resp: reqwest::Response,
    mut on_event: impl FnMut(SseEvent) -> anyhow::Result<bool>,
) -> anyhow::Result<()> {
    let mut stream = resp.bytes_stream();
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let mut event: Option<String> = None;
    let mut data = String::new();
    while let Some(chunk) = stream.next().await {
        buf.extend_from_slice(&chunk?);
        let mut start = 0;
        while let Some(pos) = buf[start..].iter().position(|b| *b == b'\n') {
            let mut line = &buf[start..start + pos];
            start += pos + 1;
            if line.last() == Some(&b'\r') {
                line = &line[..line.len() - 1];
            }
            if line.is_empty() {
                if !data.is_empty() || event.is_some() {
                    let ev = SseEvent {
                        event: event.take(),
                        data: std::mem::take(&mut data),
                    };
                    if !on_event(ev)? {
                        return Ok(());
                    }
                }
                continue;
            }
            let line = std::str::from_utf8(line)?;
            if let Some(rest) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
            } else if let Some(rest) = line.strip_prefix("event:") {
                event = Some(rest.trim().to_string());
            }
        }
        buf.drain(..start);
    }
    if !data.is_empty() {
        on_event(SseEvent { event, data })?;
    }
    Ok(())
}
