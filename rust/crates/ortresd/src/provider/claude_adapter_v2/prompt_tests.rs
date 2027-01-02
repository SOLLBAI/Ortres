use std::collections::HashMap;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;

const SIMPLE: &str = "%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj\n3 0 obj << /Type /Page /Parent 2 0 R >> endobj\n%%EOF";

fn pages(text: &str) -> Option<u64> {
    estimate_pdf_pages(text.as_bytes())
}

/// The steering scenarios of 2476 "preserves $name with native PDFs, images, and paths on sends
/// and steering" that turn on the page count.
#[test]
fn counts_the_pages_only_of_a_plain_page_tree() {
    assert_eq!(pages(SIMPLE), Some(1));
    let before_end = |suffix: &str| SIMPLE.replace("%%EOF", &format!("{suffix}\n%%EOF"));
    for (name, text) in [
        ("invalid", "This is not a PDF".to_owned()),
        (
            "invalid-page-tree",
            "%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 42 >>\nendobj\ntrailer\n<< /Root 1 0 R >>\n%%EOF".to_owned(),
        ),
        (
            "object-stream",
            before_end("4 0 obj << /Type /ObjStm /Filter /FlateDecode /Length 1000000000 >> stream\nx\nendstream endobj"),
        ),
        ("encrypted", before_end("4 0 obj << /Encrypt 9 0 R >> stream\nx\nendstream endobj")),
        ("cyclic-tree", before_end("4 0 obj << /Count 0 /Kids [2 0 R] >> stream\nx\nendstream endobj")),
        ("unterminated-string", before_end("(unfinished")),
        ("missing-eof", SIMPLE.replace("%%EOF", "")),
        ("escaped-name", SIMPLE.replace("/Type /Page ", "/Type /Pa#67e ")),
        ("incremental", before_end("/Prev 42")),
        ("indirect-count", SIMPLE.replace("/Count 1", "/Count 4 0 R")),
        (
            "indirect-type",
            before_end("4 0 obj << /Type 5 0 R >> endobj\n5 0 obj /Annot endobj"),
        ),
        (
            "indirect-kids",
            SIMPLE
                .replace("/Kids [3 0 R]", "/Kids 4 0 R")
                .replace("%%EOF", "4 0 obj [3 0 R] endobj\n%%EOF"),
        ),
    ] {
        assert_eq!(pages(&text), None, "{name}");
    }
}

fn steer(attachments: &[Value], directory: &str, budget: &mut PromptBudget) -> Value {
    let input = PromptInput {
        text: "Continue.",
        attachments,
        attachments_dir: directory,
        ..PromptInput::default()
    };
    make_claude_user_message_with_attachments(&input, budget).unwrap()["message"]["content"].clone()
}

fn documents(content: &Value) -> usize {
    let blocks = content.as_array().unwrap();
    blocks
        .iter()
        .filter(|block| block["type"] == "document")
        .count()
}

/// The scenarios "pages", "bytes", "aggregate-pages", "retained-pages" and "pasted-text" of 2476.
#[test]
fn a_document_past_the_page_budget_stays_a_path() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().to_string_lossy().into_owned();
    let save = |id: &str, pages: usize| {
        let mut text = format!(
            "%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Count {pages} >> endobj\n"
        );
        for page in 0..pages {
            text += &format!("{} 0 obj << /Type /Page >> endobj\n", page + 3);
        }
        std::fs::write(directory.path().join(format!("{id}.pdf")), text + "%%EOF").unwrap();
        json!({
            "type": "file", "id": id, "name": "a.pdf",
            "mimeType": "application/pdf", "sizeBytes": 4,
        })
    };
    let budget = || {
        PromptBudget::new(ClaudePromptReservation {
            bytes: 30_000_000,
            pages: 100,
        })
    };
    let first = save("first-12345678-1234-1234-1234-123456789abc", 60);
    let second = save("second-12345678-1234-1234-1234-123456789abc", 60);
    let long = save("long-12345678-1234-1234-1234-123456789abc", 101);

    assert_eq!(documents(&steer(&[long], &root, &mut budget())), 0);
    let mut spent = budget();
    assert_eq!(
        documents(&steer(&[first.clone(), second], &root, &mut spent)),
        1
    );
    assert_eq!(spent.reserved.pages, 60);
    assert_eq!(
        documents(&steer(std::slice::from_ref(&first), &root, &mut spent)),
        0
    );

    let mut pasted = first.clone();
    pasted["source"] = json!({ "_tag": "pasted-text" });
    assert_eq!(documents(&steer(&[pasted], &root, &mut budget())), 0);

    let path = directory
        .path()
        .join("first-12345678-1234-1234-1234-123456789abc.pdf");
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_len(20 * 1024 * 1024 + 1).unwrap();
    assert_eq!(documents(&steer(&[first], &root, &mut budget())), 0);
}

#[test]
fn a_comment_at_the_start_is_literal_text_not_a_slash_command() {
    let entry = ProviderAdapterV2AppContextEntry {
        key: "note".to_owned(),
        text: "seen".to_owned(),
        trusted: Some(true),
    };
    for text in [
        "/** How many items? */\nThen fix it.",
        "// note\nThen fix it.",
    ] {
        let mut message = make_claude_user_message(&PromptInput {
            text,
            ..PromptInput::default()
        });
        assert_eq!(message["message"]["content"], json!(text));
        assert_eq!(message["client_composed"], json!(true));
        let mut budget = PromptBudget::new(ClaudePromptReservation {
            bytes: 10_000,
            pages: 0,
        });
        assert!(add_app_context(&mut message, &[&entry], &mut budget));
        assert_eq!(
            message["message"]["content"][0]["text"],
            "<note>seen</note>"
        );
        assert_eq!(message["message"]["content"][1]["text"], json!(text));
        assert_eq!(message["client_composed"], json!(true));
    }

    let mut command = make_claude_user_message(&PromptInput {
        text: "/review src/lib.rs",
        ..PromptInput::default()
    });
    assert!(command.get("client_composed").is_none());
    let mut budget = PromptBudget::new(ClaudePromptReservation {
        bytes: 10_000,
        pages: 0,
    });
    assert!(!add_app_context(&mut command, &[&entry], &mut budget));
    assert_eq!(command["message"]["content"], json!("/review src/lib.rs"));
}

// 6115 "keeps a /goal that mentions a skill as one native goal command"
#[test]
fn a_goal_that_mentions_a_skill_stays_one_command() {
    let skills = HashMap::from([(
        "review".to_owned(),
        ClaudeSkillTarget {
            path: "/home/me/.claude/skills/review/SKILL.md".to_owned(),
            user_invocation_only: None,
        },
    )]);
    let message = make_claude_user_message(&PromptInput {
        text: "/goal fix all the gaps.\ndecompile target.ipa into ./target/\n$review",
        skills: Some(&skills),
        ..PromptInput::default()
    });
    let content = message["message"]["content"].as_str().unwrap();
    assert!(
        content.starts_with("/goal fix all the gaps.\ndecompile target.ipa into ./target/\n"),
        "{content}"
    );
}

#[test]
fn skill_mentions_start_after_the_handoff_history() {
    assert_eq!(skill_mentions_from("anything", "anything", None), 0);
    // The prefix is not part of the history's length, which counts UTF-16 units.
    let text = "🙂 $old\n\n$new";
    let prompt = format!("Ultrathink:\n{text}");
    let start = skill_mentions_from(&prompt, text, Some(9));
    assert_eq!(&prompt[start..], "$new");
}
