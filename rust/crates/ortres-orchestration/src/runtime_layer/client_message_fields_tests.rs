use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;

fn with(mut value: Value, fields: Value) -> Value {
    for (key, field) in fields.as_object().unwrap() {
        value[key] = field.clone();
    }
    value
}

fn without(mut value: Value, field: &str) -> Value {
    value.as_object_mut().unwrap().remove(field);
    value
}

fn file() -> Value {
    json!({ "type": "file", "id": "pending-1", "name": "a.txt", "mimeType": "text/plain",
        "sizeBytes": 1 })
}

#[test]
fn takes_the_files_that_a_client_uploads() {
    let image = json!({ "type": "image", "mimeType": "image/PNG", "sizeBytes": 0 });
    for attachment in [
        file(),
        with(file(), json!({ "source": { "_tag": "pasted-text" } })),
        with(file(), json!({ "sizeBytes": 50 * 1024 * 1024 })),
        with(file(), image),
    ] {
        assert!(are_attachments(&json!([attachment])), "{attachment}");
        let answers = json!({ "question": [attachment], "other": [] });
        assert!(are_answer_attachments(&answers), "{attachment}");
    }
    assert!(are_attachments(&json!([])));
}

#[test]
fn leaves_a_file_that_nodes_schema_refuses_or_changes() {
    let image = with(file(), json!({ "type": "image", "mimeType": "image/png" }));
    for attachment in [
        json!(null),
        without(file(), "name"),
        with(file(), json!({ "extra": 1 })),
        with(file(), json!({ "id": "../a" })),
        with(file(), json!({ "id": "x".repeat(129) })),
        with(file(), json!({ "name": " a.txt" })),
        with(file(), json!({ "name": "x".repeat(256) })),
        with(file(), json!({ "sizeBytes": 0 })),
        with(file(), json!({ "sizeBytes": 1.5 })),
        with(file(), json!({ "sizeBytes": 50 * 1024 * 1024 + 1 })),
        with(file(), json!({ "type": "video" })),
        with(file(), json!({ "source": { "_tag": "other" } })),
        with(image.clone(), json!({ "mimeType": "text/plain" })),
        with(image.clone(), json!({ "sizeBytes": 10 * 1024 * 1024 + 1 })),
        with(image, json!({ "source": { "kind": "snap-shot" } })),
    ] {
        assert!(!are_attachments(&json!([attachment])), "{attachment}");
    }
    assert!(!are_attachments(&json!({})));
    let many = vec![file(); 101];
    assert!(!are_answer_attachments(&json!({ "question": many })));
}

/// One record of each kind.
fn records() -> Vec<Value> {
    let file = json!({ "attachmentId": "pending-1", "name": "a", "mimeType": "image/png",
        "sizeBytes": 1 });
    let element = json!({ "pageUrl": "", "pageTitle": null, "tagName": "div", "selector": "#a",
        "htmlPreview": "<div>", "componentName": null, "styles": "", "source": {
            "functionName": null, "fileName": "a.tsx", "lineNumber": 1, "columnNumber": null,
        } });
    let pull_request = json!({ "number": 1, "title": "", "url": "", "headBranch": "a",
        "baseBranch": "b", "state": "open", "isDraft": false });
    let kinds = [
        ("image", file.clone()),
        ("file", file),
        (
            "terminal",
            json!({ "terminalId": "t", "terminalLabel": "Shell", "lineStart": 1, "lineEnd": 1,
                "text": "ls" }),
        ),
        ("element", element.clone()),
        (
            "preview-annotation",
            json!({ "annotationId": "a", "pageUrl": "", "pageTitle": null, "comment": "",
                "targetSummary": "", "styleChanges": ["a"], "elements": [element],
                "elementIds": ["a"], "regionCount": 0, "strokeCount": 1,
                "styleChangeDetails": [{ "targetId": "a", "selector": null, "property": "color",
                    "previousValue": "red", "value": "blue" }],
                "screenshotContextId": "image_1" }),
        ),
        (
            "review-comment",
            json!({ "sectionId": "s", "sectionTitle": "", "filePath": "a.rs", "startIndex": 0,
                "endIndex": 2, "rangeLabel": "", "text": "", "diff": "", "fenceLanguage": "rs",
                "pullRequest": pull_request }),
        ),
        ("mention", json!({ "path": "src/a.rs" })),
        ("skill", json!({ "name": "tidy" })),
        (
            "thread",
            json!({ "environmentId": "e", "threadId": "t", "title": "" }),
        ),
        ("environment", json!({ "environmentId": "e" })),
        (
            "response",
            json!({ "itemId": "i", "citation": { "version": 1, "environmentId": "e",
                "threadId": "t", "messageId": "m", "text": "Hi", "start": 0, "end": 2,
                "prefix": "", "suffix": "", "comment": "" },
                "subagents": [{ "threadId": "s", "title": "", "environmentId": "e" }] }),
        ),
    ];
    let records = kinds.into_iter().map(|(kind, fields)| {
        let base = json!({ "version": 1, "kind": kind, "label": "", "contextId": kind });
        with(base, fields)
    });
    records.collect()
}

fn context(records: Vec<Value>) -> Value {
    json!({ "version": 1, "records": records })
}

#[test]
fn takes_every_kind_of_record_and_nothing_beside_its_fields() {
    assert!(is_context(&context(records())));
    assert!(is_context(&context(Vec::new())));
    for record in records() {
        assert!(is_context(&context(vec![record.clone()])), "{record}");
        let more = with(record.clone(), json!({ "extra": 1 }));
        assert!(!is_context(&context(vec![more])), "{record}");
        let fields = record.as_object().unwrap().keys().cloned();
        let needed = fields.filter(|field| {
            let less = without(record.clone(), field);
            !is_context(&context(vec![less]))
        });
        let optional = match record["kind"].as_str().unwrap() {
            "preview-annotation" => ANNOTATION_OPTIONS.len(),
            "review-comment" => REVIEW_COMMENT_OPTIONS.len(),
            "response" => RESPONSE_OPTIONS.len(),
            _ => 0,
        };
        let all = record.as_object().unwrap().len();
        assert_eq!(needed.count(), all - optional, "{record}");
    }
}

#[test]
fn leaves_a_context_that_nodes_schema_refuses_or_changes() {
    let of = |kind: &str, fields: Value| {
        let mut records = records().into_iter();
        with(
            records.find(|record| record["kind"] == kind).unwrap(),
            fields,
        )
    };
    for record in [
        of("mention", json!({ "path": " a" })),
        of("mention", json!({ "version": 2 })),
        of("mention", json!({ "label": "x".repeat(201) })),
        of("mention", json!({ "contextId": "a b" })),
        of("mention", json!({ "kind": "hologram" })),
        of("image", json!({ "source": { "kind": "snap-shot" } })),
        of("terminal", json!({ "lineStart": 2 })),
        of("review-comment", json!({ "startIndex": 3 })),
        of("review-comment", json!({ "fenceLanguage": null })),
        of("element", json!({ "source": {} })),
        of("response", json!({ "citation": {} })),
    ] {
        assert!(!is_context(&context(vec![record.clone()])), "{record}");
    }
    let mention = of("mention", json!({}));
    let twice = context(vec![mention.clone(), mention.clone()]);
    assert!(!is_context(&twice));
    let many = (0..201).map(|id| with(mention.clone(), json!({ "contextId": id.to_string() })));
    assert!(!is_context(&context(many.collect())));
    let guest = with(context(Vec::new()), json!({ "guest": {} }));
    assert!(!is_context(&guest));
}

#[test]
fn finds_the_files_of_every_payload() {
    let [a, b] = [file(), with(file(), json!({ "id": "b" }))];
    let command = json!({ "attachments": [a], "attachmentsByQuestionId": { "q": [b] } });
    assert_eq!(named_attachments(&command), [&a, &b]);
    let launch = json!({ "initialMessage": { "attachments": [b] } });
    assert_eq!(named_attachments(&launch), [&b]);
    assert_eq!(named_attachments(&json!({})), Vec::<&Value>::new());
}
