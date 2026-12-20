use std::collections::HashSet;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSelection {
    #[serde(rename = "instanceId")]
    pub instance_id: String,
    pub model: String,
    #[serde(default)]
    pub options: Option<Vec<ProviderOptionSelection>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderOptionSelection {
    pub id: String,
    pub value: ProviderOptionValue,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ProviderOptionValue {
    String(String),
    Bool(bool),
}

fn string_value_of(v: &ProviderOptionValue) -> String {
    match v {
        ProviderOptionValue::String(s) => s.clone(),
        ProviderOptionValue::Bool(b) => b.to_string(),
    }
}

fn is_ignorable_for_locale_compare(c: char) -> bool {
    // Node equivalent collation:
    // - NUL U+0000 ignorable: "a\u{0000}".localeCompare("a")===0
    // - ZWSP U+200B, ZWNJ U+200C, ZWJ U+200D, BOM U+FEFF, WORD JOINER U+2060, VS FE00-FE0F and E0100-E01EF ignorable: "a\u{FE0F}".localeCompare("a")===0, "\u{200B}".localeCompare("")===0
    // - PrivateUse E000 vs E001 !==0: NOT ignorable
    // - Newline \n NOT ignorable: "a\nb".localeCompare("ab")===-1, so \n NOT ignorable
    // So explicit set: NUL, ZWSP, ZWNJ, ZWJ, BOM, WORD JOINER, VS1-VS16, VS17-VS256, plus maybe soft hyphen? But NOT include \n \r \t etc and NOT PrivateUse
    if matches!(
        c,
        '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{FFFFD}' | '\u{100000}'..='\u{10FFFD}'
    ) {
        return false;
    }
    matches!(
        c,
        '\u{0000}' | '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}' | '\u{2060}' | '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}'
    )
}

fn normalize_for_locale_compare(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    // Strip ignorable characters (ZWSP etc) and NFC normalize for canonical equivalence (é == e\u{0301})
    let stripped: String = s
        .chars()
        .filter(|c| !is_ignorable_for_locale_compare(*c))
        .collect();
    stripped.nfc().collect()
}

fn canonical_options(selection: &ModelSelection) -> Vec<(String, ProviderOptionValue)> {
    let mut opts: Vec<(String, ProviderOptionValue)> = selection
        .options
        .as_ref()
        .map(|o| o.iter().map(|s| (s.id.clone(), s.value.clone())).collect())
        .unwrap_or_default();
    // TS: copySorted(..., (left, right) => idOrder !==0 ? idOrder : String(leftValue).localeCompare(String(rightValue)))
    // localeCompare considers canonical equivalence (é == e\u{0301}) and ignorable Format chars (ZWSP) as equal (0), stable keeps original order
    opts.sort_by(|a, b| {
        let a_id_norm = normalize_for_locale_compare(&a.0);
        let b_id_norm = normalize_for_locale_compare(&b.0);
        let ord = if a_id_norm == b_id_norm {
            std::cmp::Ordering::Equal
        } else {
            a_id_norm.cmp(&b_id_norm)
        };
        if ord != std::cmp::Ordering::Equal {
            ord
        } else {
            let sa = string_value_of(&a.1);
            let sb = string_value_of(&b.1);
            let sa_norm = normalize_for_locale_compare(&sa);
            let sb_norm = normalize_for_locale_compare(&sb);
            if sa_norm == sb_norm {
                std::cmp::Ordering::Equal
            } else {
                sa_norm.cmp(&sb_norm)
            }
        }
    });
    opts
}

pub fn model_selections_equal(left: &ModelSelection, right: &ModelSelection) -> bool {
    if left.instance_id != right.instance_id || left.model != right.model {
        return false;
    }
    canonical_options(left) == canonical_options(right)
}

fn parse_iso_to_epoch_millis(s: &str) -> Option<i128> {
    if let Ok(dt) = time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339) {
        let unix = dt.unix_timestamp() as i128 * 1000 + dt.millisecond() as i128;
        return Some(unix);
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnItem {
    #[serde(rename = "type")]
    pub item_type: String,
    #[serde(rename = "messageId")]
    pub message_id: String,
    #[serde(rename = "inputIntent")]
    pub input_intent: Option<String>,
    pub status: String,
    pub text: Option<String>,
    pub attachments: Option<Vec<serde_json::Value>>,
    #[serde(rename = "modelSwitch")]
    pub model_switch: Option<ModelSwitchInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSwitchInfo {
    pub from: ModelSelection,
    pub to: ModelSelection,
}

#[derive(Debug, Clone)]
pub struct Run {
    pub id: String,
    pub ordinal: i64,
    pub status: String,
    pub completed_at: Option<String>,
    pub context_handoff_id: Option<String>,
    pub user_message_id: String,
    pub model_selection: ModelSelection,
    pub started_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ThreadProjection {
    pub runs: Vec<Run>,
    pub turn_items: Vec<TurnItem>,
}

const IDLE_COMPACTION_TEXT: &str = "/compact";

fn is_ecma_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'
            | '\u{000A}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

fn ecma_trim(s: &str) -> &str {
    s.trim_matches(is_ecma_whitespace)
}

fn is_compaction_message(
    text: &Option<String>,
    attachments: &Option<Vec<serde_json::Value>>,
) -> bool {
    let Some(t) = text else { return false };
    if ecma_trim(t).to_lowercase() != IDLE_COMPACTION_TEXT {
        return false;
    }
    let len = attachments.as_ref().map(|a| a.len()).unwrap_or(0);
    len == 0
}

pub fn is_shown_user_message_item(item: &TurnItem) -> bool {
    if item.item_type != "user_message" {
        return false;
    }
    if let Some(intent) = &item.input_intent
        && intent == "queued_turn"
        && item.status == "pending"
    {
        return false;
    }
    if item.message_id.starts_with("async-answer:") {
        return false;
    }
    if is_compaction_message(&item.text, &item.attachments) {
        return false;
    }
    true
}

pub fn is_model_switch_candidate(run: &Run) -> bool {
    run.status != "rolled_back" && run.status != "queued"
}

pub fn anchors_model_switch(run: &Run, shown_message_ids: &HashSet<String>) -> bool {
    if !is_model_switch_candidate(run) {
        return false;
    }
    shown_message_ids.contains(&run.user_message_id) || run.context_handoff_id.is_some()
}

fn run_ran_after(a: &Run, b: &Run) -> bool {
    match (&a.completed_at, &b.completed_at) {
        (None, None) => a.ordinal > b.ordinal,
        (None, Some(_)) => true,
        (Some(_), None) => false,
        (Some(a_str), Some(b_str)) => {
            let a_millis = parse_iso_to_epoch_millis(a_str);
            let b_millis = parse_iso_to_epoch_millis(b_str);
            match (a_millis, b_millis) {
                (Some(a_ms), Some(b_ms)) => {
                    if a_ms == b_ms {
                        a.ordinal > b.ordinal
                    } else {
                        a_ms > b_ms
                    }
                }
                _ => {
                    if a_str == b_str {
                        a.ordinal > b.ordinal
                    } else {
                        a_str > b_str
                    }
                }
            }
        }
    }
}

pub fn model_switch_since(
    projection: &ThreadProjection,
    to: &ModelSelection,
    baseline: Option<&ModelSelection>,
) -> Option<ModelSwitchInfo> {
    let shown: HashSet<String> = projection
        .turn_items
        .iter()
        .filter(|item| item.item_type == "user_message" && is_shown_user_message_item(item))
        .map(|item| item.message_id.clone())
        .collect();

    let mut previous: Option<&Run> = None;
    for run in &projection.runs {
        if !anchors_model_switch(run, &shown) {
            continue;
        }
        match previous {
            None => previous = Some(run),
            Some(prev) => {
                if run_ran_after(run, prev) {
                    previous = Some(run);
                }
            }
        }
    }

    let from = previous.map(|r| &r.model_selection).or(baseline);

    match from {
        None => None,
        Some(f) => {
            if model_selections_equal(f, to) {
                None
            } else {
                Some(ModelSwitchInfo {
                    from: f.clone(),
                    to: to.clone(),
                })
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    fn instance_id() -> String {
        "codex".to_string()
    }
    fn selection(model: &str) -> ModelSelection {
        ModelSelection {
            instance_id: instance_id(),
            model: model.to_string(),
            options: None,
        }
    }
    fn run(message: &str, ordinal: i64, model: &str, status: &str) -> Run {
        Run {
            id: format!("run-{}", ordinal),
            ordinal,
            status: status.to_string(),
            completed_at: None,
            context_handoff_id: None,
            user_message_id: message.to_string(),
            model_selection: selection(model),
            started_at: None,
        }
    }
    fn shown(messages: &[&str]) -> Vec<TurnItem> {
        messages
            .iter()
            .map(|m| TurnItem {
                item_type: "user_message".to_string(),
                message_id: m.to_string(),
                input_intent: Some("turn_start".to_string()),
                status: "completed".to_string(),
                text: Some(m.to_string()),
                attachments: Some(vec![]),
                model_switch: None,
            })
            .collect()
    }

    #[test]
    fn measures_from_latest_run_whose_message_is_in_timeline() {
        let projection = ThreadProjection {
            runs: vec![
                run("first", 1, "a", "completed"),
                run("failed", 2, "b", "failed"),
                run("queued", 3, "c", "queued"),
                run("undone", 4, "d", "rolled_back"),
            ],
            turn_items: shown(&["first", "failed", "queued", "undone"]),
        };
        let result = model_switch_since(&projection, &selection("a"), None);
        assert_eq!(
            result,
            Some(ModelSwitchInfo {
                from: selection("b"),
                to: selection("a")
            })
        );
    }

    #[test]
    fn skips_messages_clients_hide() {
        let pending = TurnItem {
            item_type: "user_message".to_string(),
            message_id: "pending".to_string(),
            input_intent: Some("queued_turn".to_string()),
            status: "pending".to_string(),
            text: Some("pending".to_string()),
            attachments: Some(vec![]),
            model_switch: None,
        };
        let compact = TurnItem {
            item_type: "user_message".to_string(),
            message_id: "/compact".to_string(),
            input_intent: Some("turn_start".to_string()),
            status: "completed".to_string(),
            text: Some("/compact".to_string()),
            attachments: Some(vec![]),
            model_switch: None,
        };
        let answer = TurnItem {
            item_type: "user_message".to_string(),
            message_id: "async-answer:question".to_string(),
            input_intent: Some("turn_start".to_string()),
            status: "completed".to_string(),
            text: Some("async-answer:question".to_string()),
            attachments: Some(vec![]),
            model_switch: None,
        };
        let first = TurnItem {
            item_type: "user_message".to_string(),
            message_id: "first".to_string(),
            input_intent: Some("turn_start".to_string()),
            status: "completed".to_string(),
            text: Some("first".to_string()),
            attachments: Some(vec![]),
            model_switch: None,
        };
        let projection = ThreadProjection {
            runs: vec![
                run("first", 1, "a", "completed"),
                run("pending", 2, "b", "cancelled"),
                run("/compact", 3, "c", "completed"),
                run("async-answer:question", 4, "d", "completed"),
            ],
            turn_items: vec![first, pending, compact, answer],
        };
        let result = model_switch_since(&projection, &selection("c"), None);
        assert_eq!(
            result,
            Some(ModelSwitchInfo {
                from: selection("a"),
                to: selection("c")
            })
        );
    }

    #[test]
    fn counts_wake_whose_handoff_row_shows_swap() {
        let mut wake = run("wake", 2, "other", "completed");
        wake.context_handoff_id = Some("handoff".to_string());
        let projection = ThreadProjection {
            runs: vec![run("first", 1, "a", "completed"), wake],
            turn_items: shown(&["first"]),
        };
        let result = model_switch_since(&projection, &selection("other"), None);
        assert_eq!(result, None);
    }

    #[test]
    fn records_nothing_for_first_run_or_unchanged_selection() {
        let projection = ThreadProjection {
            runs: vec![],
            turn_items: vec![],
        };
        assert_eq!(model_switch_since(&projection, &selection("a"), None), None);
        assert_eq!(
            model_switch_since(&projection, &selection("a"), Some(&selection("b"))),
            Some(ModelSwitchInfo {
                from: selection("b"),
                to: selection("a")
            })
        );
        let projection2 = ThreadProjection {
            runs: vec![run("first", 1, "a", "completed")],
            turn_items: shown(&["first"]),
        };
        assert_eq!(
            model_switch_since(&projection2, &selection("a"), None),
            None
        );
    }

    #[test]
    fn orders_by_actual_instant_with_different_offsets() {
        // Regression: lexical string compare reverses order when offsets differ
        // "2024-01-01T00:00:00Z" = midnight UTC
        // "2024-01-01T01:00:00+02:00" = 23:00 previous day UTC = earlier
        // Lexical "00:00:00Z" < "01:00:00+02:00" but chronological Z midnight is later
        let run_midnight_z = Run {
            id: "midnight".to_string(),
            ordinal: 1,
            status: "completed".to_string(),
            completed_at: Some("2024-01-01T00:00:00Z".to_string()),
            context_handoff_id: None,
            user_message_id: "first".to_string(),
            model_selection: selection("a"),
            started_at: None,
        };
        let run_prev_day_plus2 = Run {
            id: "prev".to_string(),
            ordinal: 2,
            status: "completed".to_string(),
            completed_at: Some("2024-01-01T01:00:00+02:00".to_string()),
            context_handoff_id: None,
            user_message_id: "first".to_string(),
            model_selection: selection("a"),
            started_at: None,
        };
        // midnight Z is later than prev day 23:00 UTC
        assert!(run_ran_after(&run_midnight_z, &run_prev_day_plus2));
        assert!(!run_ran_after(&run_prev_day_plus2, &run_midnight_z));

        // Same instant with different offsets should be equal, ordinal decides
        let run_same_z = Run {
            id: "same_z".to_string(),
            ordinal: 1,
            status: "completed".to_string(),
            completed_at: Some("2024-01-01T00:00:00Z".to_string()),
            context_handoff_id: None,
            user_message_id: "first".to_string(),
            model_selection: selection("a"),
            started_at: None,
        };
        let run_same_offset = Run {
            id: "same_offset".to_string(),
            ordinal: 2,
            status: "completed".to_string(),
            completed_at: Some("2024-01-01T01:00:00+01:00".to_string()),
            context_handoff_id: None,
            user_message_id: "first".to_string(),
            model_selection: selection("a"),
            started_at: None,
        };
        assert!(run_ran_after(&run_same_offset, &run_same_z));
    }

    #[test]
    fn boolean_option_vs_string_option_are_different() {
        // Regression: true vs "true" should be considered different values
        let with_bool = ModelSelection {
            instance_id: instance_id(),
            model: "a".to_string(),
            options: Some(vec![ProviderOptionSelection {
                id: "fastMode".to_string(),
                value: ProviderOptionValue::Bool(true),
            }]),
        };
        let with_string = ModelSelection {
            instance_id: instance_id(),
            model: "a".to_string(),
            options: Some(vec![ProviderOptionSelection {
                id: "fastMode".to_string(),
                value: ProviderOptionValue::String("true".to_string()),
            }]),
        };
        assert!(!model_selections_equal(&with_bool, &with_string));
        // Same bool should be equal
        let with_bool2 = ModelSelection {
            instance_id: instance_id(),
            model: "a".to_string(),
            options: Some(vec![ProviderOptionSelection {
                id: "fastMode".to_string(),
                value: ProviderOptionValue::Bool(true),
            }]),
        };
        assert!(model_selections_equal(&with_bool, &with_bool2));
    }

    #[test]
    fn same_id_with_bool_and_string_order_matters() {
        // TS sort stable by String(value), so [true, "true"] and ["true", true] same ID keep original order
        // and are considered different because strict equality checks type at same index
        let selection_a = ModelSelection {
            instance_id: instance_id(),
            model: "a".to_string(),
            options: Some(vec![
                ProviderOptionSelection {
                    id: "opt".to_string(),
                    value: ProviderOptionValue::Bool(true),
                },
                ProviderOptionSelection {
                    id: "opt".to_string(),
                    value: ProviderOptionValue::String("true".to_string()),
                },
            ]),
        };
        let selection_b = ModelSelection {
            instance_id: instance_id(),
            model: "a".to_string(),
            options: Some(vec![
                ProviderOptionSelection {
                    id: "opt".to_string(),
                    value: ProviderOptionValue::String("true".to_string()),
                },
                ProviderOptionSelection {
                    id: "opt".to_string(),
                    value: ProviderOptionValue::Bool(true),
                },
            ]),
        };
        // With stable sort by String(value) = "true" for both, order preserved, so [true, "true"] vs ["true", true] remain different order
        // Then strict equality compares Bool true vs String "true" at index 0 -> different -> not equal
        // Previous Rust impl sorted by type String < Bool, so both would become [String "true", Bool true] same order and be considered equal (bug)
        assert!(
            !model_selections_equal(&selection_a, &selection_b),
            "[true, \"true\"] vs [\"true\", true] same ID should be different per TS stable sort"
        );
    }

    #[test]
    fn same_id_with_composed_vs_decomposed_unicode_order_matters() {
        // TS localeCompare with default locale considers é (precomposed U+00E9) and e + combining acute U+0301 as equal (canonical equivalence)
        // So stable sort keeps original order when String(value) are locale-equal
        // Byte comparison would say é (C3 A9) vs e + \u{0301} (65 CC 81) different and reorder, losing divider
        // Fix: use NFC normalization for locale-aware equality, returning Equal to keep stable order

        let precomposed = "é".to_string(); // U+00E9
        let decomposed = "e\u{0301}".to_string(); // e + combining acute

        // Same ID, values é and e+acute – should be considered different order matters, but localeCompare says equal, so stable keeps original order
        // Then strict equality will compare different byte sequences? Actually precomposed vs decomposed are different byte sequences but NFC normalized equal
        // For model_selections_equal, after NFC normalization, they would be considered equal in sort (Equal), stable keeps original order
        // Then strict value equality: String "é" vs String "e\u{0301}" are different byte-wise, so not equal as ProviderOptionValue::String (different content)
        // So selections with same ID but values é vs e+acute should be considered different? Let's test.

        // Two selections same ID, one has é, other has e+acute – after NFC both become é, so String(value) equal, stable keeps order, but strict value compare: "é" vs "e\u{0301}" are different strings (byte different), so not equal -> different per strict equality, which matches TS? Actually TS String("é") = "é", String("e\u{0301}") = "e\u{0301}" – they are different strings byte-wise but localeCompare says 0? localeCompare returns 0 for canonical equivalence, but strict === says different. So modelSelectionsEqual should compare with === which distinguishes é vs e+acute? In JS, "é" === "e\u{0301}" is false (different code units), but localeCompare returns 0. So for sorting, localeCompare says equal (keep order), but for final equality check, === says different if one is precomposed and other decomposed. So selections with é vs e+acute should be different.

        // Our test: two selections each have one option with same ID but different values (é vs e+acute) – they should be considered different because strict value compare different

        let selection_precomposed = ModelSelection {
            instance_id: instance_id(),
            model: "a".to_string(),
            options: Some(vec![ProviderOptionSelection {
                id: "opt".to_string(),
                value: ProviderOptionValue::String(precomposed.clone()),
            }]),
        };
        let selection_decomposed = ModelSelection {
            instance_id: instance_id(),
            model: "a".to_string(),
            options: Some(vec![ProviderOptionSelection {
                id: "opt".to_string(),
                value: ProviderOptionValue::String(decomposed.clone()),
            }]),
        };

        // With NFC normalization, string values "é" and "e\u{0301}" both NFC to "é", so sort comparator returns Equal, stable keeps order, but strict equality of values: "é" != "e\u{0301}" byte-wise, so not equal
        assert!(
            !model_selections_equal(&selection_precomposed, &selection_decomposed),
            "é vs e+\\u{{0301}} same ID should be different per strict === even though localeCompare 0"
        );

        // Same ID with [é, e+acute] vs [e+acute, é] – stable sort keeps original order because localeCompare 0, then strict compare at index0: é vs e+acute different -> not equal
        let selection_a = ModelSelection {
            instance_id: instance_id(),
            model: "a".to_string(),
            options: Some(vec![
                ProviderOptionSelection {
                    id: "opt".to_string(),
                    value: ProviderOptionValue::String(precomposed.clone()),
                },
                ProviderOptionSelection {
                    id: "opt".to_string(),
                    value: ProviderOptionValue::String(decomposed.clone()),
                },
            ]),
        };
        let selection_b = ModelSelection {
            instance_id: instance_id(),
            model: "a".to_string(),
            options: Some(vec![
                ProviderOptionSelection {
                    id: "opt".to_string(),
                    value: ProviderOptionValue::String(decomposed.clone()),
                },
                ProviderOptionSelection {
                    id: "opt".to_string(),
                    value: ProviderOptionValue::String(precomposed.clone()),
                },
            ]),
        };

        // With byte cmp, é (C3 A9) vs e+acute (65 CC 81) – byte cmp would order differently and could make them equal after sort? Let's see: byte cmp of "é" vs "e\u{0301}" – "é" bytes C3 A9, "e\u{0301}" bytes 65 CC 81 – first byte C3 (195) vs 65 (101), so C3 > 65, so "é" > "e\u{0301}" byte-wise, so sort would swap order vs stable keep original. With NFC normalization, both become "é", Equal, stable keeps original order, so selections remain different order and strict compare fails at index0 -> not equal, which matches TS keeping original order and concluding different.
        assert!(
            !model_selections_equal(&selection_a, &selection_b),
            "[é, e+acute] vs [e+acute, é] same ID should be different per TS stable sort keeping order when localeCompare 0"
        );
    }

    #[test]
    fn same_id_with_id_composed_vs_decomposed_order_matters() {
        // Regression for ID comparator: Rust cmp byte vs TS localeCompare
        // ID "é" vs "e\u{0301}" – byte cmp different, but localeCompare 0 (canonical equivalence)
        // With same value, two lists [id=é, value=1] and [id=e+acute, value=1] same value but different ID byte representation
        // Actually same ID case: IDs é and e+acute are considered equal via localeCompare (0), so stable sort keeps original order
        // Then strict ID equality check: "é" !== "e\u{0301}" byte-wise, so selections should be different? No, ID equality in model_selections_equal is after canonical sort, it compares (id, value) tuples with strict equality
        // For this test, we have same value but different ID representation (é vs e+acute) – after NFC, IDs equal, so sort keeps original order, but strict ID compare: "é" vs "e\u{0301}" different strings byte-wise, so not equal? Actually ID strings "é" and "e\u{0301}" are different byte-wise, so (id, value) tuples differ
        // To test ID comparator, we have two selections each with single option, IDs é vs e+acute, same value "x" – they should be considered different? No, after NFC, IDs equal, so sort comparator returns Equal, stable keeps order, but then equality check: id "é" vs "e\u{0301}" different byte-wise, so not equal? Actually model_selections_equal compares (id, value) tuples with strict equality: id "é" != "e\u{0301}" byte-wise, so not equal – meaning selections with IDs that are canonical equivalent but byte different are considered different? In TS, localeCompare for ID would say 0, so stable keeps order, but then id === comparison would be false for "é" !== "e\u{0301}" (strict string compare in JS, "é" === "e\u{0301}" is false because different code units), so not equal – matches our Rust strict compare.

        // For this regression, we test two selections:
        // selection_a: options [(id=é, value="1"), (id=e+acute, value="1")] – same value "1", IDs é and e+acute locale-equal
        // selection_b: options [(id=e+acute, value="1"), (id=é, value="1")] – same IDs but swapped order
        // With byte cmp for ID, é (C3 A9) vs e+acute (65 CC 81) – byte cmp would order e+acute first (65 < 195), so both lists would be sorted to [e+acute, é] same order and be considered equal (bug)
        // With NFC locale-aware, IDs equal via NFC, so comparator returns Equal, stable keeps original order, so selections remain [é, e+acute] vs [e+acute, é] different order, and strict ID compare at index0: é vs e+acute different -> not equal (correct per TS keeping order)

        let precomposed = "é".to_string();
        let decomposed = "e\u{0301}".to_string();

        let selection_a = ModelSelection {
            instance_id: instance_id(),
            model: "a".to_string(),
            options: Some(vec![
                ProviderOptionSelection {
                    id: precomposed.clone(),
                    value: ProviderOptionValue::String("1".to_string()),
                },
                ProviderOptionSelection {
                    id: decomposed.clone(),
                    value: ProviderOptionValue::String("1".to_string()),
                },
            ]),
        };
        let selection_b = ModelSelection {
            instance_id: instance_id(),
            model: "a".to_string(),
            options: Some(vec![
                ProviderOptionSelection {
                    id: decomposed.clone(),
                    value: ProviderOptionValue::String("1".to_string()),
                },
                ProviderOptionSelection {
                    id: precomposed.clone(),
                    value: ProviderOptionValue::String("1".to_string()),
                },
            ]),
        };

        assert!(
            !model_selections_equal(&selection_a, &selection_b),
            "[é, e+acute] IDs vs [e+acute, é] same values should be different per TS stable sort when ID localeCompare 0"
        );
    }

    #[test]
    fn variation_selector_and_private_use_locale_compare() {
        // Node: "a\u{FE0F}".localeCompare("a") === 0 (VS16 FE0F ignorable)
        // But "\u{E000}".localeCompare("\u{E001}") !== 0 (PrivateUse not ignorable)
        // With same ID, [a+VS16, a] vs [a, a+VS16] should be different? Actually VS16 ignored, so IDs "a\u{FE0F}" and "a" localeCompare 0, stable keeps original order, then strict ID compare "a\u{FE0F}" !== "a" byte-wise, so selections different
        // For PrivateUse, E000 vs E001 not equal via localeCompare, so sort orders them, but strict ID compare different, so selections different as well? Actually if IDs E000 and E001 different, localeCompare !==0, so sort orders by NFC cmp, which would order E000 < E001, so both lists [E000, E001] and [E001, E000] would be sorted to same order [E000, E001] and be equal? But TS says E000 vs E001 !==0, so localeCompare not 0, so sort would order them, but if both lists have same IDs but swapped order, after sorting they become same order, so equal? Need to think.

        // For this regression, we test:
        // - "a\u{FE0F}" vs "a" should be considered equal via localeCompare (VS16 ignorable), so stable sort keeps original order
        let id_with_vs16 = "a\u{FE0F}".to_string();
        let id_a = "a".to_string();

        let norm_vs16 = normalize_for_locale_compare(&id_with_vs16);
        let norm_a = normalize_for_locale_compare(&id_a);
        assert_eq!(
            norm_vs16, norm_a,
            "a+VS16 vs a should be equal after stripping ignorable VS16"
        );

        // PrivateUse E000 vs E001 should NOT be equal
        let id_e000 = "\u{E000}".to_string();
        let id_e001 = "\u{E001}".to_string();
        let norm_e000 = normalize_for_locale_compare(&id_e000);
        let norm_e001 = normalize_for_locale_compare(&id_e001);
        assert_ne!(
            norm_e000, norm_e001,
            "PrivateUse E000 vs E001 should NOT be equal via localeCompare"
        );

        // Test same ID with VS16 vs without: selections should be different per strict ID compare, but sort keeps order
        let selection_a = ModelSelection {
            instance_id: instance_id(),
            model: "a".to_string(),
            options: Some(vec![
                ProviderOptionSelection {
                    id: id_with_vs16.clone(),
                    value: ProviderOptionValue::String("1".to_string()),
                },
                ProviderOptionSelection {
                    id: id_a.clone(),
                    value: ProviderOptionValue::String("1".to_string()),
                },
            ]),
        };
        let selection_b = ModelSelection {
            instance_id: instance_id(),
            model: "a".to_string(),
            options: Some(vec![
                ProviderOptionSelection {
                    id: id_a.clone(),
                    value: ProviderOptionValue::String("1".to_string()),
                },
                ProviderOptionSelection {
                    id: id_with_vs16.clone(),
                    value: ProviderOptionValue::String("1".to_string()),
                },
            ]),
        };

        // With localeCompare, IDs "a\u{FE0F}" and "a" are equal (0), so stable sort keeps original order
        // Then strict ID compare: "a\u{FE0F}" !== "a" byte-wise, so selections different
        assert!(
            !model_selections_equal(&selection_a, &selection_b),
            "[a+VS16, a] vs [a, a+VS16] same values should be different per TS stable sort when ID localeCompare 0"
        );

        // PrivateUse E000 vs E001: localeCompare !==0, so sort orders them (E000 < E001), both lists become [E000, E001] same order, then strict compare same IDs same order -> equal? Actually if both selections have same IDs but swapped order, after sorting by ID (E000 < E001), both become [E000, E001] same order, and values same "1", so equal per strict compare? Let's test
        let selection_e000_e001 = ModelSelection {
            instance_id: instance_id(),
            model: "a".to_string(),
            options: Some(vec![
                ProviderOptionSelection {
                    id: id_e000.clone(),
                    value: ProviderOptionValue::String("1".to_string()),
                },
                ProviderOptionSelection {
                    id: id_e001.clone(),
                    value: ProviderOptionValue::String("1".to_string()),
                },
            ]),
        };
        let selection_e001_e000 = ModelSelection {
            instance_id: instance_id(),
            model: "a".to_string(),
            options: Some(vec![
                ProviderOptionSelection {
                    id: id_e001.clone(),
                    value: ProviderOptionValue::String("1".to_string()),
                },
                ProviderOptionSelection {
                    id: id_e000.clone(),
                    value: ProviderOptionValue::String("1".to_string()),
                },
            ]),
        };

        // With localeCompare, E000 vs E001 !==0, so sort orders them: E000 < E001, so both become [E000, E001] same order, equal
        assert!(
            model_selections_equal(&selection_e000_e001, &selection_e001_e000),
            "[E000, E001] vs [E001, E000] should be equal after sorting by ID localeCompare !==0"
        );
    }

    #[test]
    fn control_nul_is_ignorable_for_locale_compare() {
        // Node: "a\u{0000}".localeCompare("a") === 0 (Control NUL ignorable)
        // With same value ID a / a\u{0000} order matters, stable keeps original order, strict ID compare different -> not equal
        let id_a = "a".to_string();
        let id_a_nul = "a\u{0000}".to_string();

        let norm_a = normalize_for_locale_compare(&id_a);
        let norm_a_nul = normalize_for_locale_compare(&id_a_nul);
        assert_eq!(
            norm_a, norm_a_nul,
            "a + NUL vs a should be equal after stripping ignorable Control"
        );

        let selection_a = ModelSelection {
            instance_id: instance_id(),
            model: "a".to_string(),
            options: Some(vec![
                ProviderOptionSelection {
                    id: id_a.clone(),
                    value: ProviderOptionValue::String("1".to_string()),
                },
                ProviderOptionSelection {
                    id: id_a_nul.clone(),
                    value: ProviderOptionValue::String("1".to_string()),
                },
            ]),
        };
        let selection_b = ModelSelection {
            instance_id: instance_id(),
            model: "a".to_string(),
            options: Some(vec![
                ProviderOptionSelection {
                    id: id_a_nul.clone(),
                    value: ProviderOptionValue::String("1".to_string()),
                },
                ProviderOptionSelection {
                    id: id_a.clone(),
                    value: ProviderOptionValue::String("1".to_string()),
                },
            ]),
        };

        assert!(
            !model_selections_equal(&selection_a, &selection_b),
            "[a, a+NUL] vs [a+NUL, a] same values should be different per TS stable sort when ID localeCompare 0"
        );
    }

    #[test]
    fn compaction_uses_ecma_trim_for_bom_and_u0085() {
        // Regression: Rust trim() differs from JS trim() for BOM and U+0085
        // "\u{FEFF}/compact\u{FEFF}" should be recognized as compaction (BOM trimmed)
        // "\u{0085}/compact\u{0085}" should NOT be recognized (U+0085 not trimmed by JS)

        let bom_compaction = Some("\u{FEFF}/compact\u{FEFF}".to_string());
        assert!(
            is_compaction_message(&bom_compaction, &Some(vec![])),
            "BOM should be trimmed per ECMA, /compact with BOM should be compaction"
        );

        let next_line_compaction = Some("\u{0085}/compact\u{0085}".to_string());
        assert!(
            !is_compaction_message(&next_line_compaction, &Some(vec![])),
            "U+0085 NEXT LINE should NOT be trimmed per ECMA, so \\u{{0085}}/compact\\u{{0085}} should NOT be compaction"
        );

        // Normal /compact still works
        let normal = Some("/compact".to_string());
        assert!(is_compaction_message(&normal, &Some(vec![])));

        // With spaces (ECMA whitespace) should still be compaction
        let spaced = Some("  /compact  ".to_string());
        assert!(is_compaction_message(&spaced, &Some(vec![])));
    }

    #[test]
    fn newline_not_ignorable_for_locale_compare() {
        // Node: "a\nb".localeCompare("ab") === -1, so newline NOT ignorable
        // With same ID and values ["a\nb","ab"] vs ["ab","a\nb"], TS sort orders them same and considers equal
        let id = "opt".to_string();
        let selection_a = ModelSelection {
            instance_id: instance_id(),
            model: "a".to_string(),
            options: Some(vec![
                ProviderOptionSelection {
                    id: id.clone(),
                    value: ProviderOptionValue::String("a\nb".to_string()),
                },
                ProviderOptionSelection {
                    id: id.clone(),
                    value: ProviderOptionValue::String("ab".to_string()),
                },
            ]),
        };
        let selection_b = ModelSelection {
            instance_id: instance_id(),
            model: "a".to_string(),
            options: Some(vec![
                ProviderOptionSelection {
                    id: id.clone(),
                    value: ProviderOptionValue::String("ab".to_string()),
                },
                ProviderOptionSelection {
                    id: id.clone(),
                    value: ProviderOptionValue::String("a\nb".to_string()),
                },
            ]),
        };

        // With newline NOT ignorable, "a\nb" vs "ab" => -1 (different), sort orders "a\nb" < "ab", so both lists become ["a\nb","ab"] same order, equal
        // If newline were ignorable (stripped to "ab"), then "a\nb" would become "ab", equal to "ab", stable keeps original order, so selections would be different
        // So this test proves newline NOT ignorable, selections should be equal

        // Check our normalize_for_locale_compare does NOT strip newline
        let norm_newline = normalize_for_locale_compare("a\nb");
        let norm_ab = normalize_for_locale_compare("ab");
        assert_ne!(
            norm_newline, norm_ab,
            "a\\nb vs ab should NOT be equal after stripping ignorable (newline NOT ignorable)"
        );

        // Now selections should be equal after sorting, because both have same values after sort
        assert!(
            model_selections_equal(&selection_a, &selection_b),
            "[\"a\\nb\",\"ab\"] vs [\"ab\",\"a\\nb\"] same ID should be equal per TS localeCompare -1"
        );
    }
}
