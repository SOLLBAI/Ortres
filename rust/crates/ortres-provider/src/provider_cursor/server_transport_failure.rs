//! Port of `packages/provider-cursor/src/server/transportFailure.ts`.

const MAX_LINE_LENGTH: usize = 4096;
const SERVER_ERROR: &str = "Something went wrong communicating with the server. Please try again.";

fn is_js_whitespace(character: char) -> bool {
    matches!(
        character,
        '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn trim_end_js(text: &str) -> &str {
    text.trim_end_matches(is_js_whitespace)
}

fn trim_js(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

fn is_line_terminator(character: char) -> bool {
    matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn is_transport_error(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("Error: ") else {
        return false;
    };
    if let Some(retriable) = rest.strip_prefix("RetriableError: ") {
        return !retriable.starts_with("[internal]")
            && !retriable.is_empty()
            && !retriable.chars().any(is_line_terminator);
    }
    let Some(connect) = rest.strip_prefix("ConnectError: [") else {
        return false;
    };
    for code in ["unavailable", "aborted", "deadline_exceeded"] {
        let Some(after_open) = connect.strip_prefix(code) else {
            continue;
        };
        let Some(after_close) = after_open.strip_prefix(']') else {
            continue;
        };
        if !after_close.chars().any(is_line_terminator) {
            return true;
        }
    }
    false
}

fn is_stack_frame(text: &str) -> bool {
    let mut characters = text.chars().peekable();
    let mut leading = 0usize;
    while let Some(&character) = characters.peek() {
        if is_js_whitespace(character) {
            characters.next();
            leading += 1;
        } else {
            break;
        }
    }
    if leading == 0 {
        return false;
    }
    let rest: String = characters.collect();
    let Some(after_at) = rest.strip_prefix("at") else {
        return false;
    };
    after_at.chars().next().is_some_and(is_js_whitespace)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ReplyState {
    disqualified: bool,
    failure: Option<String>,
}

fn consume_line(state: &mut ReplyState, line: &str) {
    if state.disqualified {
        return;
    }
    let text = trim_end_js(line);
    if is_transport_error(text) || text == SERVER_ERROR {
        state.failure = Some(text.to_owned());
    } else if !trim_js(text).is_empty() && !(state.failure.is_some() && is_stack_frame(text)) {
        state.disqualified = true;
        state.failure = None;
    }
}

#[derive(Debug, Clone, Default)]
pub struct CursorTransportFailure {
    state: ReplyState,
    line: String,
}

fn js_length(text: &str) -> usize {
    text.encode_utf16().count()
}

impl CursorTransportFailure {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, text: &str) {
        for (index, part) in text.split('\n').enumerate() {
            if self.state.disqualified {
                return;
            }
            if index > 0 {
                consume_line(&mut self.state, &self.line);
                self.line.clear();
            }
            if js_length(&self.line) + js_length(part) > MAX_LINE_LENGTH {
                self.state.disqualified = true;
                self.state.failure = None;
                self.line.clear();
                return;
            }
            self.line.push_str(part);
        }
    }

    pub fn failure(&self) -> Option<String> {
        let mut state = self.state.clone();
        consume_line(&mut state, &self.line);
        state.failure
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIAGNOSTIC: &str = "Error: RetriableError: WritableIterable is closed";

    fn failure_for(chunks: &[String]) -> Option<String> {
        let mut reply = CursorTransportFailure::new();
        for chunk in chunks {
            reply.push(chunk);
        }
        reply.failure()
    }

    fn chunks(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn spread(message: &str) -> Vec<String> {
        message
            .chars()
            .map(|character| character.to_string())
            .collect()
    }

    fn assert_diagnostic(message: &str) {
        assert_eq!(failure_for(&[message.to_owned()]), Some(message.to_owned()));
        assert_eq!(failure_for(&spread(message)), Some(message.to_owned()));
    }

    #[test]
    fn recognizes_retriable_error_diagnostic() {
        assert_diagnostic(DIAGNOSTIC);
    }

    #[test]
    fn recognizes_connect_error_diagnostic() {
        assert_diagnostic("Error: ConnectError: [unavailable] transport closed");
    }

    #[test]
    fn recognizes_server_error_diagnostic() {
        assert_diagnostic(SERVER_ERROR);
    }

    #[test]
    fn recognizes_a_standalone_failure_with_a_stack_trace() {
        let message = "\n".to_owned() + DIAGNOSTIC + "\n    at send (cli.js:1:2)\n\n";
        assert_eq!(
            failure_for(&[
                "\n".to_owned(),
                DIAGNOSTIC.to_owned(),
                "\n    at send (cli.js:1:2)\n\n".to_owned()
            ]),
            Some(DIAGNOSTIC.to_owned())
        );
        assert_eq!(failure_for(&[message]), Some(DIAGNOSTIC.to_owned()));
    }

    #[test]
    fn preserves_prose_quoting_the_diagnostic() {
        assert_eq!(
            failure_for(&spread(&("The error was ".to_owned() + DIAGNOSTIC))),
            None
        );
    }

    #[test]
    fn preserves_code_fences_quoting_the_diagnostic() {
        assert_eq!(
            failure_for(&spread(&("```text\n".to_owned() + DIAGNOSTIC + "\n```"))),
            None
        );
    }

    #[test]
    fn ignores_connect_error_with_unauthenticated_code() {
        assert_eq!(
            failure_for(&spread("Error: ConnectError: [unauthenticated] sign in")),
            None
        );
    }

    #[test]
    fn ignores_internal_retriable_error() {
        assert_eq!(
            failure_for(&spread(
                "Error: RetriableError: [internal] Failed to run step, exceeded max retries"
            )),
            None
        );
    }

    #[test]
    fn tracks_fences_across_long_lines_without_retaining_the_answer() {
        let long = "x".repeat(100_000);
        assert_eq!(
            failure_for(&chunks(&["```\n", &long, "\n", DIAGNOSTIC])),
            None
        );
        assert_eq!(
            failure_for(&chunks(&["```", &long, "\n", DIAGNOSTIC])),
            None
        );
        assert_eq!(failure_for(&chunks(&[&long, "\n", DIAGNOSTIC])), None);
    }

    #[test]
    fn does_not_retain_a_previous_failure_after_new_output() {
        let mut reply = CursorTransportFailure::new();
        reply.push(DIAGNOSTIC);
        assert_eq!(reply.failure(), Some(DIAGNOSTIC.to_owned()));
        reply.push("\nRecovered successfully.");
        assert_eq!(reply.failure(), None);
    }
}
