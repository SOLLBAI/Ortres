#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingUserInputOption {
    pub label: String,
    pub value: Option<String>,
}

/// TS `PendingUserInputQuestion`. Every `?: boolean` / `?: string` is an `Option`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingUserInputQuestion {
    pub id: String,
    pub options: Vec<PendingUserInputOption>,
    pub multi_select: Option<bool>,
    pub allow_custom_answer: Option<bool>,
    pub initial_answer: Option<String>,
    pub required: Option<bool>,
    pub min_selections: Option<u32>,
    pub max_selections: Option<u32>,
}

fn selection_limits(question: &PendingUserInputQuestion) -> (usize, Option<usize>) {
    if question.multi_select != Some(true) {
        return (0, None);
    }
    (
        question.min_selections.unwrap_or(0) as usize,
        question.max_selections.map(|max| max as usize),
    )
}

fn selection_count_allowed(question: &PendingUserInputQuestion, count: usize) -> bool {
    let (min, max) = selection_limits(question);
    count >= min && max.is_none_or(|max| count <= max)
}

/// TS `PendingUserInputDraftAnswer`. A missing key is `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingUserInputDraftAnswer {
    pub selected_option_values: Option<Vec<String>>,
    pub custom_answer: Option<String>,
    pub attachment_count: Option<u32>,
    pub attachments_blocked: Option<bool>,
}

/// TS `PendingUserInputAnswer = string | ReadonlyArray<string>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingUserInputAnswer {
    Text(String),
    Values(Vec<String>),
}

fn js_trim(value: &str) -> &str {
    let edge = |c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}';
    value.trim_matches(edge)
}

fn normalize_draft_answer(value: Option<&str>) -> Option<&str> {
    let value = value?;
    let trimmed = js_trim(value);
    (!trimmed.is_empty()).then_some(trimmed)
}

fn resolve_pending_user_input_option_value(
    question: &PendingUserInputQuestion,
    value: &str,
) -> Option<String> {
    if question
        .options
        .iter()
        .any(|option| option.value.as_deref() == Some(value))
    {
        return Some(value.to_string());
    }

    let label = js_trim(value);
    if !label.is_empty()
        && question
            .options
            .iter()
            .any(|option| option.value.is_none() && js_trim(&option.label) == label)
    {
        Some(label.to_string())
    } else {
        None
    }
}

pub fn normalize_selected_option_values(
    question: &PendingUserInputQuestion,
    value: Option<&[String]>,
) -> Vec<String> {
    let Some(entries) = value else {
        return Vec::new();
    };

    let mut normalized: Vec<String> = Vec::new();
    for entry in entries {
        if let Some(resolved) = resolve_pending_user_input_option_value(question, entry)
            && !normalized.contains(&resolved)
        {
            normalized.push(resolved);
        }
    }
    normalized
}

pub fn resolve_pending_user_input_answer(
    question: &PendingUserInputQuestion,
    draft: Option<&PendingUserInputDraftAnswer>,
) -> Option<PendingUserInputAnswer> {
    if draft.and_then(|draft| draft.attachments_blocked) == Some(true) {
        return None;
    }

    let custom_answer = if question.allow_custom_answer == Some(false) {
        None
    } else if question.initial_answer.is_some() {
        draft.and_then(|draft| draft.custom_answer.clone())
    } else {
        normalize_draft_answer(draft.and_then(|draft| draft.custom_answer.as_deref()))
            .map(str::to_string)
    };
    if let Some(answer) = custom_answer.as_deref()
        && !answer.is_empty()
    {
        if !selection_count_allowed(question, 1) {
            return None;
        }
        return Some(PendingUserInputAnswer::Text(answer.to_string()));
    }
    if question.required == Some(false) && question.options.is_empty() {
        return Some(PendingUserInputAnswer::Text(String::new()));
    }

    let selected = normalize_selected_option_values(
        question,
        draft.and_then(|draft| draft.selected_option_values.as_deref()),
    );
    let fallback = if custom_answer.is_some() {
        custom_answer
    } else if question.allow_custom_answer != Some(false)
        && draft.and_then(|draft| draft.attachment_count).unwrap_or(0) > 0
    {
        Some(String::new())
    } else {
        None
    };
    if question.multi_select == Some(true) {
        if !selected.is_empty() {
            if !selection_count_allowed(question, selected.len()) {
                return None;
            }
            return Some(PendingUserInputAnswer::Values(selected));
        }
        if let Some(answer) = fallback {
            if !selection_count_allowed(question, 0) {
                return None;
            }
            return Some(PendingUserInputAnswer::Text(answer));
        }
        if !selection_count_allowed(question, 0) {
            return None;
        }
        return if question.required == Some(true) {
            None
        } else {
            Some(PendingUserInputAnswer::Values(Vec::new()))
        };
    }
    selected
        .into_iter()
        .next()
        .map(PendingUserInputAnswer::Text)
        .or_else(|| fallback.map(PendingUserInputAnswer::Text))
}

pub fn set_pending_user_input_custom_answer(
    question: &PendingUserInputQuestion,
    draft: Option<&PendingUserInputDraftAnswer>,
    custom_answer: &str,
) -> PendingUserInputDraftAnswer {
    if question.allow_custom_answer == Some(false) {
        return draft.cloned().unwrap_or_default();
    }

    let selected = if question.initial_answer.is_some() || !js_trim(custom_answer).is_empty() {
        None
    } else {
        Some(normalize_selected_option_values(
            question,
            draft.and_then(|draft| draft.selected_option_values.as_deref()),
        ))
    };
    let mut result = PendingUserInputDraftAnswer {
        custom_answer: Some(custom_answer.to_string()),
        ..PendingUserInputDraftAnswer::default()
    };
    if let Some(values) = selected
        && !values.is_empty()
    {
        result.selected_option_values = Some(values);
    }
    result
}

pub fn is_pending_user_input_option_selected(
    question: &PendingUserInputQuestion,
    draft: Option<&PendingUserInputDraftAnswer>,
    option_value: &str,
) -> bool {
    if question.allow_custom_answer != Some(false)
        && normalize_draft_answer(draft.and_then(|draft| draft.custom_answer.as_deref())).is_some()
    {
        return false;
    }

    let Some(resolved) = resolve_pending_user_input_option_value(question, option_value) else {
        return false;
    };
    normalize_selected_option_values(
        question,
        draft.and_then(|draft| draft.selected_option_values.as_deref()),
    )
    .contains(&resolved)
}

pub fn toggle_pending_user_input_option_selection(
    question: &PendingUserInputQuestion,
    draft: Option<&PendingUserInputDraftAnswer>,
    option_value: &str,
) -> PendingUserInputDraftAnswer {
    let Some(resolved) = resolve_pending_user_input_option_value(question, option_value) else {
        return draft.cloned().unwrap_or_default();
    };

    if question.multi_select == Some(true) {
        let selected = normalize_selected_option_values(
            question,
            draft.and_then(|draft| draft.selected_option_values.as_deref()),
        );
        let at_max = selection_limits(question)
            .1
            .is_some_and(|max| selected.len() >= max);
        let next: Vec<String> = if selected.contains(&resolved) {
            selected
                .into_iter()
                .filter(|value| value.as_str() != resolved.as_str())
                .collect()
        } else {
            let mut next = selected;
            if !at_max {
                next.push(resolved);
            }
            next
        };
        let mut result = PendingUserInputDraftAnswer {
            custom_answer: Some(String::new()),
            ..PendingUserInputDraftAnswer::default()
        };
        if !next.is_empty() {
            result.selected_option_values = Some(next);
        }
        return result;
    }

    PendingUserInputDraftAnswer {
        custom_answer: Some(String::new()),
        selected_option_values: Some(vec![resolved]),
        ..PendingUserInputDraftAnswer::default()
    }
}

pub fn build_pending_user_input_answers(
    questions: &[PendingUserInputQuestion],
    draft_answers: &std::collections::HashMap<String, PendingUserInputDraftAnswer>,
) -> Option<Vec<(String, PendingUserInputAnswer)>> {
    let mut entries: Vec<(String, PendingUserInputAnswer)> = Vec::new();
    for question in questions {
        let draft = draft_answers.get(&question.id);
        let answer = resolve_pending_user_input_answer(question, draft);
        let Some(answer) = answer else {
            // An optional single choice left unselected is skipped: it gets no entry.
            if question.required == Some(false)
                && draft.and_then(|draft| draft.attachments_blocked) != Some(true)
            {
                continue;
            }
            return None;
        };
        if let Some(entry) = entries.iter_mut().find(|(id, _)| id == &question.id) {
            entry.1 = answer;
        } else {
            entries.push((question.id.clone(), answer));
        }
    }
    Some(entries)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn option(label: &str) -> PendingUserInputOption {
        PendingUserInputOption {
            label: label.to_string(),
            value: None,
        }
    }

    fn valued(label: &str, value: &str) -> PendingUserInputOption {
        PendingUserInputOption {
            label: label.to_string(),
            value: Some(value.to_string()),
        }
    }

    fn question(id: &str, options: Vec<PendingUserInputOption>) -> PendingUserInputQuestion {
        PendingUserInputQuestion {
            id: id.to_string(),
            options,
            multi_select: None,
            allow_custom_answer: None,
            initial_answer: None,
            required: None,
            min_selections: None,
            max_selections: None,
        }
    }

    fn single() -> PendingUserInputQuestion {
        PendingUserInputQuestion {
            multi_select: Some(false),
            ..question(
                "scope",
                vec![option("Orchestration-first"), option("Node.js")],
            )
        }
    }

    fn native() -> PendingUserInputQuestion {
        PendingUserInputQuestion {
            allow_custom_answer: Some(false),
            multi_select: Some(false),
            ..question(
                "result",
                vec![valued("Result", " first\t"), valued("Result", "second")],
            )
        }
    }

    fn text() -> PendingUserInputQuestion {
        question("t", Vec::new())
    }

    fn draft_with_custom(custom_answer: &str) -> PendingUserInputDraftAnswer {
        PendingUserInputDraftAnswer {
            custom_answer: Some(custom_answer.to_string()),
            ..PendingUserInputDraftAnswer::default()
        }
    }

    fn draft_with_selected(selected: &[&str]) -> PendingUserInputDraftAnswer {
        PendingUserInputDraftAnswer {
            selected_option_values: Some(selected.iter().map(|value| value.to_string()).collect()),
            ..PendingUserInputDraftAnswer::default()
        }
    }

    fn drafts(
        entries: Vec<(&str, PendingUserInputDraftAnswer)>,
    ) -> HashMap<String, PendingUserInputDraftAnswer> {
        entries
            .into_iter()
            .map(|(id, draft)| (id.to_string(), draft))
            .collect()
    }

    fn text_answer(value: &str) -> PendingUserInputAnswer {
        PendingUserInputAnswer::Text(value.to_string())
    }

    fn values_answer(values: &[&str]) -> PendingUserInputAnswer {
        PendingUserInputAnswer::Values(values.iter().map(|value| value.to_string()).collect())
    }

    #[test]
    fn blocks_a_multiselect_below_its_minimum_and_stops_at_its_maximum() {
        let question = PendingUserInputQuestion {
            multi_select: Some(true),
            required: Some(true),
            min_selections: Some(2),
            max_selections: Some(2),
            ..question("pair", vec![option("One"), option("Two"), option("Three")])
        };
        let one = draft_with_selected(&["One"]);
        assert_eq!(
            resolve_pending_user_input_answer(&question, Some(&one)),
            None
        );
        let picked_two = toggle_pending_user_input_option_selection(&question, Some(&one), "Two");
        assert_eq!(
            resolve_pending_user_input_answer(&question, Some(&picked_two)),
            Some(values_answer(&["One", "Two"]))
        );
        let picked_three =
            toggle_pending_user_input_option_selection(&question, Some(&picked_two), "Three");
        assert_eq!(
            resolve_pending_user_input_answer(&question, Some(&picked_three)),
            Some(values_answer(&["One", "Two"]))
        );
    }

    #[test]
    fn resolve_preserves_initial_answer_and_cleared_text() {
        let question = PendingUserInputQuestion {
            initial_answer: Some("Hello".to_string()),
            ..text()
        };
        assert_eq!(
            resolve_pending_user_input_answer(&question, Some(&draft_with_custom("  Edited\n\n"))),
            Some(text_answer("  Edited\n\n"))
        );
        assert_eq!(
            resolve_pending_user_input_answer(&question, Some(&draft_with_custom(""))),
            Some(text_answer(""))
        );
        assert_eq!(resolve_pending_user_input_answer(&question, None), None);
    }

    #[test]
    fn resolve_trims_typed_text() {
        assert_eq!(
            resolve_pending_user_input_answer(&text(), Some(&draft_with_custom("  hi  "))),
            Some(text_answer("hi"))
        );
        assert_eq!(
            resolve_pending_user_input_answer(&text(), Some(&draft_with_custom(" "))),
            None
        );
    }

    #[test]
    fn resolve_optional_empty_question_accepts_blank() {
        let question = PendingUserInputQuestion {
            required: Some(false),
            ..text()
        };
        assert_eq!(
            resolve_pending_user_input_answer(&question, None),
            Some(text_answer(""))
        );
    }

    #[test]
    fn resolve_custom_answer_wins_over_selected() {
        let draft = PendingUserInputDraftAnswer {
            selected_option_values: Some(vec!["Node.js".to_string()]),
            custom_answer: Some("custom".to_string()),
            ..PendingUserInputDraftAnswer::default()
        };
        assert_eq!(
            resolve_pending_user_input_answer(&single(), Some(&draft)),
            Some(text_answer("custom"))
        );
    }

    #[test]
    fn resolve_matches_label_after_trim() {
        assert_eq!(
            resolve_pending_user_input_answer(
                &single(),
                Some(&draft_with_selected(&["  Node.js "]))
            ),
            Some(text_answer("Node.js"))
        );
    }

    #[test]
    fn resolve_does_not_match_labels_when_options_have_values() {
        assert_eq!(
            resolve_pending_user_input_answer(&native(), Some(&draft_with_selected(&["Result"]))),
            None
        );
    }

    #[test]
    fn resolve_attachments() {
        let attachment = PendingUserInputDraftAnswer {
            attachment_count: Some(1),
            ..PendingUserInputDraftAnswer::default()
        };
        assert_eq!(
            resolve_pending_user_input_answer(&single(), Some(&attachment)),
            Some(text_answer(""))
        );
        let blocked = PendingUserInputDraftAnswer {
            attachments_blocked: Some(true),
            ..attachment.clone()
        };
        assert_eq!(
            resolve_pending_user_input_answer(&single(), Some(&blocked)),
            None
        );
        let no_custom = PendingUserInputQuestion {
            allow_custom_answer: Some(false),
            ..single()
        };
        assert_eq!(
            resolve_pending_user_input_answer(&no_custom, Some(&attachment)),
            None
        );
    }

    #[test]
    fn resolve_multiselect_defaults_and_required() {
        let multi = PendingUserInputQuestion {
            multi_select: Some(true),
            ..single()
        };
        let empty = PendingUserInputDraftAnswer::default();
        assert_eq!(
            resolve_pending_user_input_answer(&multi, Some(&empty)),
            Some(values_answer(&[]))
        );
        let required = PendingUserInputQuestion {
            required: Some(true),
            ..multi
        };
        assert_eq!(
            resolve_pending_user_input_answer(&required, Some(&empty)),
            None
        );
    }

    #[test]
    fn resolve_multiselect_deduplicates_and_drops_unknown() {
        let multi = PendingUserInputQuestion {
            multi_select: Some(true),
            ..single()
        };
        assert_eq!(
            resolve_pending_user_input_answer(
                &multi,
                Some(&draft_with_selected(&[
                    "Node.js",
                    "Node.js",
                    "x",
                    "Orchestration-first"
                ]))
            ),
            Some(values_answer(&["Node.js", "Orchestration-first"]))
        );
    }

    #[test]
    fn normalize_selected_values() {
        let values = vec![
            "Node.js".to_string(),
            " Node.js".to_string(),
            "zzz".to_string(),
        ];
        assert_eq!(
            normalize_selected_option_values(&single(), Some(&values)),
            vec!["Node.js".to_string()]
        );
        assert_eq!(
            normalize_selected_option_values(&single(), None),
            Vec::<String>::new()
        );
    }

    #[test]
    fn set_custom_is_rejected_when_custom_answers_are_disallowed() {
        assert_eq!(
            set_pending_user_input_custom_answer(&native(), None, "Other"),
            PendingUserInputDraftAnswer::default()
        );
    }

    #[test]
    fn set_custom_keeps_or_drops_selection() {
        let draft = draft_with_selected(&["Node.js"]);
        assert_eq!(
            set_pending_user_input_custom_answer(&single(), Some(&draft), "  "),
            PendingUserInputDraftAnswer {
                custom_answer: Some("  ".to_string()),
                selected_option_values: Some(vec!["Node.js".to_string()]),
                ..PendingUserInputDraftAnswer::default()
            }
        );
        assert_eq!(
            set_pending_user_input_custom_answer(&single(), Some(&draft), "typed"),
            PendingUserInputDraftAnswer {
                custom_answer: Some("typed".to_string()),
                ..PendingUserInputDraftAnswer::default()
            }
        );
        let initial = PendingUserInputQuestion {
            initial_answer: Some("x".to_string()),
            ..single()
        };
        assert_eq!(
            set_pending_user_input_custom_answer(&initial, None, ""),
            PendingUserInputDraftAnswer {
                custom_answer: Some(String::new()),
                ..PendingUserInputDraftAnswer::default()
            }
        );
        assert_eq!(
            set_pending_user_input_custom_answer(
                &single(),
                Some(&draft_with_selected(&["nope"])),
                ""
            ),
            PendingUserInputDraftAnswer {
                custom_answer: Some(String::new()),
                ..PendingUserInputDraftAnswer::default()
            }
        );
    }

    #[test]
    fn toggle_chain_on_multiselect_native_question() {
        let question = PendingUserInputQuestion {
            multi_select: Some(true),
            ..native()
        };
        let first = toggle_pending_user_input_option_selection(&question, None, " first\t");
        assert_eq!(
            first,
            PendingUserInputDraftAnswer {
                custom_answer: Some(String::new()),
                selected_option_values: Some(vec![" first\t".to_string()]),
                ..PendingUserInputDraftAnswer::default()
            }
        );
        let both = toggle_pending_user_input_option_selection(&question, Some(&first), "second");
        assert_eq!(
            both,
            PendingUserInputDraftAnswer {
                custom_answer: Some(String::new()),
                selected_option_values: Some(vec![" first\t".to_string(), "second".to_string()]),
                ..PendingUserInputDraftAnswer::default()
            }
        );
        let second = toggle_pending_user_input_option_selection(&question, Some(&both), " first\t");
        assert_eq!(
            second,
            PendingUserInputDraftAnswer {
                custom_answer: Some(String::new()),
                selected_option_values: Some(vec!["second".to_string()]),
                ..PendingUserInputDraftAnswer::default()
            }
        );
        let none = toggle_pending_user_input_option_selection(&question, Some(&second), "second");
        assert_eq!(
            none,
            PendingUserInputDraftAnswer {
                custom_answer: Some(String::new()),
                ..PendingUserInputDraftAnswer::default()
            }
        );
    }

    #[test]
    fn native_single_toggle_and_selection() {
        let first = toggle_pending_user_input_option_selection(&native(), None, " first\t");
        assert_eq!(
            first,
            PendingUserInputDraftAnswer {
                custom_answer: Some(String::new()),
                selected_option_values: Some(vec![" first\t".to_string()]),
                ..PendingUserInputDraftAnswer::default()
            }
        );
        assert!(is_pending_user_input_option_selected(
            &native(),
            Some(&first),
            " first\t"
        ));
        assert!(!is_pending_user_input_option_selected(
            &native(),
            Some(&first),
            "second"
        ));
        assert_eq!(
            toggle_pending_user_input_option_selection(&native(), Some(&first), "Result"),
            first
        );
        assert_eq!(
            toggle_pending_user_input_option_selection(&native(), None, "Result"),
            PendingUserInputDraftAnswer::default()
        );
    }

    #[test]
    fn option_selected_honors_custom_answer() {
        let with_custom = PendingUserInputDraftAnswer {
            selected_option_values: Some(vec!["Node.js".to_string()]),
            custom_answer: Some("x".to_string()),
            ..PendingUserInputDraftAnswer::default()
        };
        assert!(!is_pending_user_input_option_selected(
            &single(),
            Some(&with_custom),
            "Node.js"
        ));
        let blank_custom = PendingUserInputDraftAnswer {
            custom_answer: Some(" ".to_string()),
            ..with_custom
        };
        assert!(is_pending_user_input_option_selected(
            &single(),
            Some(&blank_custom),
            " Node.js "
        ));
    }

    #[test]
    fn build_answers_in_question_order() {
        let compat = question("compat", vec![option("Keep")]);
        let answers = build_pending_user_input_answers(
            &[single(), compat],
            &drafts(vec![
                ("scope", draft_with_selected(&["Orchestration-first"])),
                ("compat", draft_with_custom("Keep the envelope")),
            ]),
        );
        assert_eq!(
            answers,
            Some(vec![
                ("scope".to_string(), text_answer("Orchestration-first")),
                ("compat".to_string(), text_answer("Keep the envelope")),
            ])
        );
    }

    #[test]
    fn build_returns_none_while_any_question_is_unanswered() {
        let extras = PendingUserInputQuestion {
            multi_select: Some(true),
            ..question("extras", vec![option("Lint")])
        };
        let answers = build_pending_user_input_answers(
            &[single(), extras],
            &drafts(vec![("extras", PendingUserInputDraftAnswer::default())]),
        );
        assert_eq!(answers, None);
    }

    #[test]
    fn build_omits_an_unselected_optional_single_choice() {
        let extras = PendingUserInputQuestion {
            id: "extras".to_string(),
            options: vec![
                PendingUserInputOption {
                    label: "true".to_string(),
                    value: Some("true".to_string()),
                },
                PendingUserInputOption {
                    label: "false".to_string(),
                    value: Some("false".to_string()),
                },
            ],
            allow_custom_answer: Some(false),
            required: Some(false),
            ..single()
        };
        let mode = PendingUserInputQuestion {
            id: "mode".to_string(),
            options: vec![
                PendingUserInputOption {
                    label: r#""""#.to_string(),
                    value: Some(String::new()),
                },
                PendingUserInputOption {
                    label: "fast".to_string(),
                    value: Some("fast".to_string()),
                },
            ],
            allow_custom_answer: Some(false),
            required: Some(false),
            ..single()
        };
        assert_eq!(
            build_pending_user_input_answers(&[extras.clone(), mode.clone()], &HashMap::new()),
            Some(Vec::new())
        );
        let chosen = drafts(vec![
            ("extras", draft_with_selected(&["false"])),
            ("mode", draft_with_selected(&[""])),
        ]);
        assert_eq!(
            build_pending_user_input_answers(&[extras.clone(), mode.clone()], &chosen),
            Some(vec![
                ("extras".to_string(), text_answer("false")),
                ("mode".to_string(), text_answer("")),
            ])
        );
        let blocked = drafts(vec![(
            "extras",
            PendingUserInputDraftAnswer {
                attachments_blocked: Some(true),
                ..PendingUserInputDraftAnswer::default()
            },
        )]);
        assert_eq!(
            build_pending_user_input_answers(&[extras.clone(), mode.clone()], &blocked),
            None
        );
        let required = PendingUserInputQuestion {
            required: None,
            ..extras
        };
        assert_eq!(
            build_pending_user_input_answers(&[required, mode], &HashMap::new()),
            None
        );
    }

    #[test]
    fn build_keeps_one_entry_for_repeated_id() {
        let answers = build_pending_user_input_answers(
            &[single(), single()],
            &drafts(vec![("scope", draft_with_selected(&["Node.js"]))]),
        );
        assert_eq!(
            answers,
            Some(vec![("scope".to_string(), text_answer("Node.js"))])
        );
    }

    #[test]
    fn build_keeps_first_position_and_last_answer_for_repeated_id() {
        let first_b = PendingUserInputQuestion {
            id: "b".to_string(),
            ..single()
        };
        let first_a = PendingUserInputQuestion {
            id: "a".to_string(),
            ..single()
        };
        let second_b = PendingUserInputQuestion {
            id: "b".to_string(),
            options: vec![option("Z")],
            ..single()
        };
        let answers = build_pending_user_input_answers(
            &[first_b, first_a, second_b],
            &drafts(vec![
                ("b", draft_with_custom("one")),
                ("a", draft_with_custom("two")),
            ]),
        );
        assert_eq!(
            answers,
            Some(vec![
                ("b".to_string(), text_answer("one")),
                ("a".to_string(), text_answer("two")),
            ])
        );
    }

    #[test]
    fn build_keeps_proto_and_name_question_ids() {
        let proto = PendingUserInputQuestion {
            id: "__proto__".to_string(),
            options: vec![option("Server"), option("Web")],
            multi_select: Some(true),
            ..single()
        };
        let name = PendingUserInputQuestion {
            id: "name".to_string(),
            ..single()
        };
        let answers = build_pending_user_input_answers(
            &[proto, name],
            &drafts(vec![
                ("__proto__", draft_with_selected(&["Server", "Web"])),
                ("name", draft_with_selected(&["Orchestration-first"])),
            ]),
        );
        assert_eq!(
            answers,
            Some(vec![
                ("__proto__".to_string(), values_answer(&["Server", "Web"])),
                ("name".to_string(), text_answer("Orchestration-first")),
            ])
        );
    }

    #[test]
    fn js_trim_matches_javascript() {
        assert_eq!(js_trim("\u{85}x"), "\u{85}x");
        assert_eq!(js_trim("\u{feff}x\u{a0}"), "x");
        assert_eq!(js_trim("\u{2028}x\u{3000}"), "x");
    }
}
