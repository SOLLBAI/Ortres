/// TS `ComposerDispatchMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComposerDispatchMode {
    Auto,
    Queue,
    Steer,
    Restart,
}

/// TS `ActiveTurnComposerAction` (`ComposerDispatchMode` without `"auto"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveTurnComposerAction {
    Queue,
    Steer,
    Restart,
}

pub fn resolve_composer_dispatch_mode(
    running: bool,
    alternate_modifier: bool,
    active_turn_default: Option<ActiveTurnComposerAction>,
    can_steer: Option<bool>,
) -> ComposerDispatchMode {
    if !running {
        return ComposerDispatchMode::Auto;
    }
    if can_steer == Some(false) {
        return ComposerDispatchMode::Queue;
    }
    let default_action = active_turn_default.unwrap_or(ActiveTurnComposerAction::Steer);
    if alternate_modifier {
        return if default_action == ActiveTurnComposerAction::Queue {
            ComposerDispatchMode::Steer
        } else {
            ComposerDispatchMode::Queue
        };
    }
    match default_action {
        ActiveTurnComposerAction::Queue => ComposerDispatchMode::Queue,
        ActiveTurnComposerAction::Steer => ComposerDispatchMode::Steer,
        ActiveTurnComposerAction::Restart => ComposerDispatchMode::Restart,
    }
}

pub struct CompactionMessage<'a> {
    pub id: &'a str,
    pub text: &'a str,
    /// `attachments?.length ?? 0`
    pub attachment_count: usize,
}

pub fn compaction_blocks_steering(
    compact_command_is_active: bool,
    compaction_running: bool,
    steers_during_compaction: bool,
    run_user_message_id: Option<&str>,
    messages: Option<&[CompactionMessage<'_>]>,
) -> bool {
    if compact_command_is_active {
        return true;
    }
    if !compaction_running {
        return false;
    }
    if !steers_during_compaction {
        return true;
    }
    let Some(run_user_message_id) = run_user_message_id else {
        return false;
    };
    let message = messages.and_then(|messages| {
        messages
            .iter()
            .find(|message| message.id == run_user_message_id)
    });
    let attachment_count = message.map_or(0, |message| message.attachment_count);
    let text = message.map_or("", |message| message.text);
    attachment_count == 0 && is_compact_command(text)
}

pub fn alternate_composer_dispatch_action(
    active_turn_default: Option<ActiveTurnComposerAction>,
) -> ActiveTurnComposerAction {
    match resolve_composer_dispatch_mode(true, true, active_turn_default, None) {
        ComposerDispatchMode::Queue => ActiveTurnComposerAction::Queue,
        ComposerDispatchMode::Steer => ActiveTurnComposerAction::Steer,
        ComposerDispatchMode::Restart => ActiveTurnComposerAction::Restart,
        ComposerDispatchMode::Auto => ActiveTurnComposerAction::Queue,
    }
}

pub fn composer_runs_draft_locally(
    text: &str,
    holds_only_text: bool,
    side_chat: bool,
    usage_limits: bool,
    fresh_session: bool,
) -> bool {
    if side_chat && parse_side_chat_command(text).is_some() {
        return true;
    }
    if !holds_only_text {
        return false;
    }
    (usage_limits && is_usage_limits_command(text))
        || (fresh_session && is_clear_composer_command(text))
}

/// JS `.trim()` and regex `\s` use the same set: Rust counts U+0085 and not U+FEFF; Node is the opposite.
fn is_js_space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

fn strip_ascii_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.as_bytes().get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix.as_bytes()) {
        text.get(prefix.len()..)
    } else {
        None
    }
}

pub fn is_compact_command(text: &str) -> bool {
    let trimmed = js_trim(text);
    let Some(rest) = strip_ascii_prefix_ci(trimmed, "/compact") else {
        return false;
    };
    rest.is_empty() || rest.chars().next().is_some_and(is_js_space)
}

/// `/clear` as the whole message arms a fresh session instead of sending.
pub fn is_clear_composer_command(text: &str) -> bool {
    js_trim(text).eq_ignore_ascii_case("/clear")
}

/// `/side [prompt]`, or its alias `/btw [prompt]`, as the whole message.
pub fn parse_side_chat_command(text: &str) -> Option<String> {
    let trimmed = js_trim(text);
    let rest = strip_ascii_prefix_ci(trimmed, "/side")
        .or_else(|| strip_ascii_prefix_ci(trimmed, "/btw"))?;
    if rest.is_empty() {
        return Some(String::new());
    }
    if !rest.chars().next().is_some_and(is_js_space) {
        return None;
    }
    Some(js_trim(rest.trim_start_matches(is_js_space)).to_owned())
}

pub fn is_usage_limits_command(prompt: &str) -> bool {
    js_trim(prompt).to_lowercase() == "/usage-limits"
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn resolves_composer_dispatch_mode() {
        assert_eq!(
            resolve_composer_dispatch_mode(false, true, None, None),
            ComposerDispatchMode::Auto
        );
        assert_eq!(
            resolve_composer_dispatch_mode(true, true, None, Some(false)),
            ComposerDispatchMode::Queue
        );
        assert_eq!(
            resolve_composer_dispatch_mode(true, false, None, None),
            ComposerDispatchMode::Steer
        );
        assert_eq!(
            resolve_composer_dispatch_mode(true, true, None, None),
            ComposerDispatchMode::Queue
        );
        assert_eq!(
            resolve_composer_dispatch_mode(true, true, Some(ActiveTurnComposerAction::Queue), None),
            ComposerDispatchMode::Steer
        );
        assert_eq!(
            resolve_composer_dispatch_mode(
                true,
                false,
                Some(ActiveTurnComposerAction::Restart),
                None
            ),
            ComposerDispatchMode::Restart
        );
        assert_eq!(
            resolve_composer_dispatch_mode(
                true,
                true,
                Some(ActiveTurnComposerAction::Restart),
                None
            ),
            ComposerDispatchMode::Queue
        );
    }

    #[test]
    fn alternates_composer_dispatch_action() {
        assert_eq!(
            alternate_composer_dispatch_action(None),
            ActiveTurnComposerAction::Queue
        );
        assert_eq!(
            alternate_composer_dispatch_action(Some(ActiveTurnComposerAction::Queue)),
            ActiveTurnComposerAction::Steer
        );
        assert_eq!(
            alternate_composer_dispatch_action(Some(ActiveTurnComposerAction::Restart)),
            ActiveTurnComposerAction::Queue
        );
    }

    #[test]
    fn compaction_blocks_steering_for_compact_user_message() {
        fn blocks(text: &str, attachment_count: usize) -> bool {
            let messages = [
                CompactionMessage {
                    id: "user",
                    text,
                    attachment_count,
                },
                CompactionMessage {
                    id: "later",
                    text: "/compact",
                    attachment_count: 0,
                },
            ];
            compaction_blocks_steering(false, true, true, Some("user"), Some(messages.as_slice()))
        }

        for text in [
            "/compact",
            "  /COMPACT  ",
            "/compact keep the debugging notes",
            "/compact\tnotes",
            "/compact\u{a0}x",
            "\n/compact",
        ] {
            assert!(blocks(text, 0), "expected {text:?} to block steering");
        }
        for text in ["Read the code", "/compactify", "please /compact"] {
            assert!(!blocks(text, 0), "expected {text:?} not to block steering");
        }
        let only_later = [CompactionMessage {
            id: "later",
            text: "/compact",
            attachment_count: 0,
        }];
        assert!(!compaction_blocks_steering(
            false,
            true,
            true,
            Some("user"),
            Some(only_later.as_slice())
        ));
        assert!(!blocks("/compact", 1));
    }

    #[test]
    fn compaction_blocks_steering_when_provider_steers_during_compaction_is_false() {
        let messages = [CompactionMessage {
            id: "user",
            text: "Read the code",
            attachment_count: 0,
        }];
        assert!(compaction_blocks_steering(
            false,
            true,
            false,
            Some("user"),
            Some(messages.as_slice())
        ));
    }

    #[test]
    fn compaction_blocks_steering_early_returns() {
        assert!(compaction_blocks_steering(true, false, true, None, None));
        let messages = [CompactionMessage {
            id: "user",
            text: "/compact",
            attachment_count: 0,
        }];
        assert!(!compaction_blocks_steering(
            false,
            false,
            false,
            Some("user"),
            Some(messages.as_slice())
        ));
        assert!(!compaction_blocks_steering(
            false,
            true,
            true,
            None,
            Some(&[])
        ));
        assert!(!compaction_blocks_steering(
            false,
            true,
            true,
            Some("x"),
            None
        ));
    }

    #[test]
    fn parses_side_chat_command() {
        assert_eq!(parse_side_chat_command("/side"), Some(String::new()));
        assert_eq!(
            parse_side_chat_command("/btw  why? "),
            Some("why?".to_owned())
        );
        assert_eq!(
            parse_side_chat_command("/SIDE\n\nmulti\nline"),
            Some("multi\nline".to_owned())
        );
        assert_eq!(parse_side_chat_command("/sidebar x"), None);
        assert_eq!(parse_side_chat_command(" /btw"), Some(String::new()));
        assert_eq!(
            parse_side_chat_command("/side\u{a0}x"),
            Some("x".to_owned())
        );
        assert_eq!(parse_side_chat_command("/side\u{85}x"), None);
    }

    #[test]
    fn detects_clear_composer_command() {
        assert!(is_clear_composer_command("/clear"));
        assert!(is_clear_composer_command(" /CLEAR \n"));
        assert!(!is_clear_composer_command("/clear now"));
        assert!(!is_clear_composer_command("/clear\u{85}"));
    }

    #[test]
    fn detects_usage_limits_command() {
        assert!(is_usage_limits_command("/usage-limits"));
        assert!(is_usage_limits_command(" /Usage-Limits "));
        assert!(!is_usage_limits_command("/usage-limits x"));
    }

    #[test]
    fn runs_draft_locally_when_the_composer_owns_the_command() {
        for text in ["/btw why?", "/usage-limits", "/clear"] {
            assert!(composer_runs_draft_locally(text, true, true, true, true));
            assert!(!composer_runs_draft_locally(
                text, true, false, false, false
            ));
        }
        assert!(!composer_runs_draft_locally(
            "fix the bug",
            true,
            true,
            true,
            true
        ));
        assert!(!composer_runs_draft_locally(
            "/clear", false, true, true, true
        ));
        assert!(composer_runs_draft_locally(
            "/side why?",
            false,
            true,
            true,
            true
        ));
    }
}
