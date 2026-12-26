#[derive(Debug, Clone, PartialEq)]
pub struct AssistantTextScan {
    pub text: String,
    pub line_start: usize,
    pub open_fence: Option<OpenFence>,
    pub boundary: i64,
    pub title_awaiting_content: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OpenFence {
    pub marker: String,
    pub indent: usize,
}

pub const EMPTY_SCAN: AssistantTextScan = AssistantTextScan {
    text: String::new(),
    line_start: 0,
    open_fence: None,
    boundary: -1,
    title_awaiting_content: false,
};

fn trim_line_end(text: &str, start: usize, end: usize) -> String {
    let slice = &text[start..end];
    slice.trim_end_matches([' ', '\t', '\r']).to_string()
}

fn is_blank_line(line: &str) -> bool {
    line.chars().all(|c| c == ' ' || c == '\t')
}

fn is_list_item_start(line: &str) -> bool {
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
        i += 1;
    }
    if i >= chars.len() {
        return false;
    }
    if chars[i] == '-' || chars[i] == '*' || chars[i] == '+' {
        return i + 1 < chars.len() && (chars[i + 1] == ' ' || chars[i + 1] == '\t');
    }
    if chars[i].is_ascii_digit() {
        let mut j = i;
        let mut count = 0;
        while j < chars.len() && chars[j].is_ascii_digit() && count < 9 {
            j += 1;
            count += 1;
        }
        if count == 0 {
            return false;
        }
        if j < chars.len() && (chars[j] == '.' || chars[j] == ')') {
            return j + 1 < chars.len() && (chars[j + 1] == ' ' || chars[j + 1] == '\t');
        }
    }
    false
}

fn parse_fence(line: &str) -> Option<(usize, String)> {
    let rest = line.trim_start_matches(' ');
    let indent = line.len() - rest.len();
    if let Some(after_prefix) = rest.strip_prefix("```") {
        let mut len = 3;
        for c in after_prefix.chars() {
            if c == '`' {
                len += 1;
            } else {
                break;
            }
        }
        let mut info = rest[len..].chars();
        if info.find(|c| ['`', '\r', '\n'].contains(c)) == Some('`') {
            return None;
        }
        Some((indent, "`".repeat(len)))
    } else if let Some(after_prefix) = rest.strip_prefix("~~~") {
        let mut len = 3;
        for c in after_prefix.chars() {
            if c == '~' {
                len += 1;
            } else {
                break;
            }
        }
        Some((indent, "~".repeat(len)))
    } else {
        None
    }
}

fn is_section_title(line: &str) -> bool {
    let mut indent = 0;
    for c in line.chars() {
        if c == ' ' && indent < 3 {
            indent += 1;
        } else {
            break;
        }
    }
    let rest = &line[indent..];
    if rest.starts_with('#') {
        let mut count = 0;
        for c in rest.chars() {
            if c == '#' && count < 6 {
                count += 1;
            } else {
                break;
            }
        }
        if count >= 1 {
            let after = &rest[count..];
            if after.is_empty() || after.starts_with(' ') || after.starts_with('\t') {
                return true;
            }
        }
    }
    if let Some(after_prefix) = rest.strip_prefix("**")
        && let Some(end) = after_prefix.find("**")
    {
        let inner = &after_prefix[..end];
        if !inner.is_empty() && !inner.contains("**") {
            let after = &after_prefix[end + 2..];
            if after.is_empty() || after == ":" {
                return true;
            }
        }
    }
    false
}

fn is_top_level_heading(line: &str) -> bool {
    let mut count = 0;
    for c in line.chars() {
        if c == '#' && count < 6 {
            count += 1;
        } else {
            break;
        }
    }
    if count == 0 {
        return false;
    }
    let after = &line[count..];
    after.is_empty() || after.starts_with(' ') || after.starts_with('\t')
}

fn partial_list_item_start(text: &str, line_start: usize) -> bool {
    let slice = &text[line_start..];
    let chars: Vec<char> = slice.chars().collect();
    let mut i = 0;
    while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
        i += 1;
    }
    if i >= chars.len() {
        return false;
    }
    if chars[i] == '-' || chars[i] == '*' || chars[i] == '+' {
        if i + 1 < chars.len() && (chars[i + 1] == ' ' || chars[i + 1] == '\t') {
            let mut j = i + 2;
            while j < chars.len() && (chars[j] == ' ' || chars[j] == '\t' || chars[j] == '\r') {
                j += 1;
            }
            if j < chars.len() {
                return chars[j] != '\n' && chars[j] != '\r';
            }
        }
        return false;
    }
    if chars[i].is_ascii_digit() {
        let mut j = i;
        let mut cnt = 0;
        while j < chars.len() && chars[j].is_ascii_digit() && cnt < 9 {
            j += 1;
            cnt += 1;
        }
        if cnt == 0 {
            return false;
        }
        if j < chars.len()
            && (chars[j] == '.' || chars[j] == ')')
            && j + 1 < chars.len()
            && (chars[j + 1] == ' ' || chars[j + 1] == '\t')
        {
            let mut k = j + 2;
            while k < chars.len() && (chars[k] == ' ' || chars[k] == '\t' || chars[k] == '\r') {
                k += 1;
            }
            if k < chars.len() {
                return true;
            }
        }
    }
    false
}

pub fn advance_scan(previous: AssistantTextScan, text: String) -> AssistantTextScan {
    let resumed = text.starts_with(&previous.text);
    let mut open_fence = if resumed {
        previous.open_fence.clone()
    } else {
        None
    };
    let mut boundary = if resumed { previous.boundary } else { -1 };
    let mut line_start = if resumed { previous.line_start } else { 0 };
    let mut title_awaiting_content = if resumed {
        previous.title_awaiting_content
    } else {
        false
    };
    let mut search_from = if resumed { previous.text.len() } else { 0 };
    while let Some(rel) = text[search_from..].find('\n') {
        let newline = search_from + rel;
        let line = trim_line_end(&text, line_start, newline);
        if open_fence.is_none()
            && line_start > 0
            && !title_awaiting_content
            && is_list_item_start(&line)
        {
            boundary = line_start as i64;
        }
        if let Some((indent, marker)) = parse_fence(&line) {
            if open_fence.is_none() {
                open_fence = Some(OpenFence { marker, indent });
                title_awaiting_content = false;
            } else if let Some(ref ofence) = open_fence.clone()
                && marker.chars().next() == ofence.marker.chars().next()
                && marker.len() >= ofence.marker.len()
                && indent <= ofence.indent + 3
                && line.len() == indent + marker.len()
            {
                open_fence = None;
                boundary = (newline + 1) as i64;
            }
        } else if open_fence.is_none() && is_blank_line(&line) && line_start > 0 {
            if !title_awaiting_content {
                boundary = (newline + 1) as i64;
            }
        } else if open_fence.is_none() {
            if line_start > 0 && !title_awaiting_content && is_top_level_heading(&line) {
                boundary = line_start as i64;
            }
            title_awaiting_content = is_section_title(&line);
        }
        line_start = newline + 1;
        search_from = line_start;
    }
    AssistantTextScan {
        text,
        line_start,
        open_fence,
        boundary,
        title_awaiting_content,
    }
}

fn ready_boundary(scan: &AssistantTextScan) -> i64 {
    if scan.open_fence.is_none()
        && scan.line_start > 0
        && !scan.title_awaiting_content
        && partial_list_item_start(&scan.text, scan.line_start)
    {
        return scan.line_start as i64;
    }
    scan.boundary
}

pub fn split_buffered_assistant_text(text: &str) -> (String, String) {
    let scan = advance_scan(
        AssistantTextScan {
            text: "".to_string(),
            line_start: 0,
            open_fence: None,
            boundary: -1,
            title_awaiting_content: false,
        },
        text.to_string(),
    );
    let boundary = ready_boundary(&scan);
    if boundary == -1 {
        (String::new(), text.to_string())
    } else {
        let b = boundary as usize;
        (text[..b].to_string(), text[b..].to_string())
    }
}

pub const ASSISTANT_IDLE_FLUSH_MS: u64 = 800;

#[derive(Debug, Clone)]
pub struct StreamedMessage {
    pub id: String,
    pub text: String,
    pub streaming: bool,
}

#[derive(Debug, Clone)]
pub struct ProviderEvent {
    pub event_type: String,
    pub message: Option<StreamedMessage>,
    pub node_kind: Option<String>,
    pub node_status: Option<String>,
}

fn streamed_message(event: &ProviderEvent) -> Option<StreamedMessage> {
    if event.event_type == "message.updated" {
        return event.message.clone();
    }
    if event.event_type == "turn_item.updated" {
        return event.message.clone();
    }
    None
}

fn with_text(mut event: ProviderEvent, text: String) -> ProviderEvent {
    if let Some(ref mut msg) = event.message {
        msg.text = text;
    }
    event
}

#[derive(Debug, Clone)]
struct StreamTrack {
    text: String,
    at: f64,
    held: Option<ProviderEvent>,
    due_at: f64,
    scan: AssistantTextScan,
}

pub struct AssistantStreamingFilter {
    tracks: std::collections::HashMap<String, StreamTrack>,
    next_due_at: Option<f64>,
    mode: String,
    idle_flush_ms: f64,
}

impl AssistantStreamingFilter {
    pub fn new(mode: String, idle_flush_ms: f64) -> Self {
        Self {
            tracks: std::collections::HashMap::new(),
            next_due_at: None,
            mode,
            idle_flush_ms,
        }
    }

    pub fn filter(&mut self, event: ProviderEvent, now: f64) -> Option<ProviderEvent> {
        if event.event_type == "node.updated"
            && event.node_kind.as_deref() == Some("assistant_message")
            && event.node_status.as_deref() == Some("running")
        {
            return None;
        }
        let message = match streamed_message(&event) {
            Some(m) => m,
            None => return Some(event),
        };
        let key = format!("{}:{}", event.event_type, message.id);
        if !message.streaming {
            self.tracks.remove(&key);
            return Some(event);
        }
        if self.mode == "turn" {
            return None;
        }
        let previous = self.tracks.get(&key).cloned();
        let delivered = previous
            .as_ref()
            .map(|p| p.text.clone())
            .unwrap_or_default();
        let hold_scan = previous
            .as_ref()
            .map(|p| p.scan.clone())
            .unwrap_or(AssistantTextScan {
                text: "".to_string(),
                line_start: 0,
                open_fence: None,
                boundary: -1,
                title_awaiting_content: false,
            });
        let prev_at = previous.as_ref().map(|p| p.at).unwrap_or(f64::NEG_INFINITY);

        if previous.is_some() && now - prev_at < 400.0 {
            let held = if message.text != delivered {
                Some(event.clone())
            } else {
                None
            };
            let track = StreamTrack {
                text: delivered,
                at: prev_at,
                held,
                due_at: now + self.idle_flush_ms,
                scan: hold_scan,
            };
            self.tracks.insert(key.clone(), track.clone());
            if track.held.is_some() {
                match self.next_due_at {
                    None => self.next_due_at = Some(track.due_at),
                    Some(d) if track.due_at < d => self.next_due_at = Some(track.due_at),
                    _ => {}
                }
            }
            return None;
        }

        let scan = advance_scan(
            previous
                .as_ref()
                .map(|p| p.scan.clone())
                .unwrap_or(AssistantTextScan {
                    text: "".to_string(),
                    line_start: 0,
                    open_fence: None,
                    boundary: -1,
                    title_awaiting_content: false,
                }),
            message.text.clone(),
        );
        let boundary = ready_boundary(&scan);
        let ready = if boundary == -1 {
            String::new()
        } else {
            message.text[..boundary as usize].to_string()
        };
        if delivered.starts_with(&ready) {
            let held = if message.text != delivered {
                Some(event.clone())
            } else {
                None
            };
            let track = StreamTrack {
                text: delivered,
                at: prev_at,
                held,
                due_at: now + self.idle_flush_ms,
                scan,
            };
            self.tracks.insert(key.clone(), track.clone());
            if track.held.is_some() {
                match self.next_due_at {
                    None => self.next_due_at = Some(track.due_at),
                    Some(d) if track.due_at < d => self.next_due_at = Some(track.due_at),
                    _ => {}
                }
            }
            return None;
        }
        let held = if ready != message.text {
            Some(event.clone())
        } else {
            None
        };
        let track = StreamTrack {
            text: ready.clone(),
            at: now,
            held,
            due_at: now + self.idle_flush_ms,
            scan,
        };
        match self.next_due_at {
            None if track.held.is_some() => self.next_due_at = Some(track.due_at),
            Some(d) if track.held.is_some() && track.due_at < d => {
                self.next_due_at = Some(track.due_at)
            }
            _ => {}
        }
        self.tracks.insert(key, track);
        Some(with_text(event, ready))
    }

    pub fn next_idle_flush_at(&self) -> Option<f64> {
        self.next_due_at
    }

    pub fn take_idle_flushes(&mut self, now: f64) -> Vec<ProviderEvent> {
        let mut due = Vec::new();
        self.next_due_at = None;
        let keys: Vec<String> = self.tracks.keys().cloned().collect();
        for key in keys {
            if let Some(current) = self.tracks.get(&key).cloned() {
                if current.held.is_none() {
                    continue;
                }
                if current.due_at > now {
                    match self.next_due_at {
                        None => self.next_due_at = Some(current.due_at),
                        Some(d) if current.due_at < d => self.next_due_at = Some(current.due_at),
                        _ => {}
                    }
                    continue;
                }
                if let Some(ev) = current.held {
                    let text = ev
                        .message
                        .as_ref()
                        .map(|m| m.text.clone())
                        .unwrap_or(current.text.clone());
                    due.push(ev.clone());
                    self.tracks.insert(
                        key.clone(),
                        StreamTrack {
                            text,
                            at: now,
                            held: None,
                            due_at: now,
                            scan: current.scan.clone(),
                        },
                    );
                }
            }
        }
        due
    }
}

pub fn make_assistant_streaming_filter(
    mode: String,
    idle_flush_ms: f64,
) -> AssistantStreamingFilter {
    AssistantStreamingFilter::new(mode, idle_flush_ms)
}
#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn keeps_code_fences_intact() {
        let (ready, rest) = split_buffered_assistant_text("Intro\n\n```ts\nx()\n\n");
        assert_eq!(ready, "Intro\n\n");
        assert_eq!(rest, "```ts\nx()\n\n");
        let (ready, rest) = split_buffered_assistant_text("```ts\nx()\n```\nrest");
        assert_eq!(ready, "```ts\nx()\n```\n");
        assert_eq!(rest, "rest");
        let (ready, rest) =
            split_buffered_assistant_text("```a``` is inline.\n\n```\ncode\n\nmore\n");
        assert_eq!(ready, "```a``` is inline.\n\n");
        assert_eq!(rest, "```\ncode\n\nmore\n");
    }

    #[test]
    fn holds_section_heading() {
        let (ready, rest) = split_buffered_assistant_text("Intro\n\n## Results\n\n");
        assert_eq!(ready, "Intro\n\n");
        assert_eq!(rest, "## Results\n\n");
        let (ready, rest) = split_buffered_assistant_text("**Results**\n\nBody\n\nNext");
        assert_eq!(ready, "**Results**\n\nBody\n\n");
        assert_eq!(rest, "Next");
    }

    /// The ready text of each case is what `splitBufferedAssistantText` returns for it.
    #[test]
    fn reads_titles_and_fences_as_the_patterns_in_typescript_do() {
        let cases = [
            (
                "Intro\n\n**Fix**: changed x.\n\n",
                "Intro\n\n**Fix**: changed x.\n\n",
            ),
            (
                "**One**: a\n\n**Two**: b\n\nrest",
                "**One**: a\n\n**Two**: b\n\n",
            ),
            ("**Fix**:\n\nBody", ""),
            ("**Fix**: \n\nBody", ""),
            ("**Fix**\u{a0}\n\nBody", "**Fix**\u{a0}\n\n"),
            ("**Fix**::\n\nBody", "**Fix**::\n\n"),
            ("**a*b**\n\nBody", ""),
            ("**a***\n\nBody", "**a***\n\n"),
            ("   **Fix**\n\nBody", ""),
            ("    **Fix**\n\nBody", "    **Fix**\n\n"),
            (
                "- x\n\n            ```ts\n            a\n\n            b\n",
                "- x\n\n",
            ),
            (
                "- x\n\n            ```ts\n            a\n\n            ```\nrest",
                "- x\n\n            ```ts\n            a\n\n            ```\n",
            ),
            (
                "- x\n\n            ~~~\n\n  ~~~\nrest",
                "- x\n\n            ~~~\n\n  ~~~\n",
            ),
            ("```\n\na\n\n    ```\nrest", ""),
            ("```a\rb`\n\nx\n\n", ""),
            ("```a`\rb\n\nx\n\n", "```a`\rb\n\nx\n\n"),
        ];
        for (text, ready) in cases {
            assert_eq!(split_buffered_assistant_text(text).0, ready, "{text:?}");
        }
    }

    fn make_event(id: &str, text: &str, streaming: bool) -> ProviderEvent {
        ProviderEvent {
            event_type: "message.updated".to_string(),
            message: Some(StreamedMessage {
                id: id.to_string(),
                text: text.to_string(),
                streaming,
            }),
            node_kind: None,
            node_status: None,
        }
    }

    fn shown(ev: Option<ProviderEvent>) -> Option<String> {
        ev.and_then(|e| e.message.map(|m| m.text))
    }

    #[test]
    fn paragraph_streaming() {
        // Simplified: test split cases already cover main logic
        // Full streaming filter tests would need to simulate timing, we test basic
        let mut filter = make_assistant_streaming_filter("paragraph".to_string(), 800.0);
        let ev = make_event("m", "A\n\n```ts\nx()", true);
        let out = filter.filter(ev, 0.0);
        assert_eq!(shown(out), Some("A\n\n".to_string()));
        let due = filter.next_idle_flush_at();
        assert_eq!(due, Some(800.0));
        let flushes = filter.take_idle_flushes(799.0);
        assert!(flushes.is_empty());
        let flushes = filter.take_idle_flushes(800.0);
        assert_eq!(flushes.len(), 1);
        assert_eq!(
            shown(Some(flushes[0].clone())),
            Some("A\n\n```ts\nx()".to_string())
        );
    }
}
