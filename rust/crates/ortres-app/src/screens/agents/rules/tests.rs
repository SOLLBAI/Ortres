use core::prelude::v1::test;

use gpui_kit::test::TestWindowExt as _;

use super::*;
use crate::screens::agents::recorded_workspace;

const TEAM: &str = "team-shop";

#[test]
fn a_rule_is_one_line_that_the_team_has_once() {
    let mut doc = recorded_workspace().doc().clone();
    let count = |doc: &Value| list(group(doc, TEAM).unwrap(), RULES).len();
    assert_eq!(rules::clean(" -  Keep\n it   short "), "Keep it short");
    let before = count(&doc);
    rules::add_rule(&mut doc, TEAM, "r1", "- Keep it short");
    rules::add_rule(&mut doc, TEAM, "r2", "KEEP IT SHORT");
    rules::add_rule(&mut doc, TEAM, "r3", "  ");
    assert_eq!(count(&doc), before + 1);
    for number in 0..30 {
        rules::add_rule(
            &mut doc,
            TEAM,
            &format!("n{number}"),
            &format!("Rule {number}"),
        );
    }
    assert_eq!(count(&doc), RULE_LIMIT);
}

#[test]
fn a_removed_rule_goes_back_to_its_place() {
    let mut doc = recorded_workspace().doc().clone();
    let before = list(group(&doc, TEAM).unwrap(), RULES).to_vec();
    let first = before[0].clone();
    rules::remove(&mut doc, TEAM, RULES, text(&first, "id"));
    rules::insert(&mut doc, TEAM, RULES, &first, 0);
    rules::insert(&mut doc, TEAM, RULES, &first, 0);
    assert_eq!(list(group(&doc, TEAM).unwrap(), RULES), before);
}

#[test]
fn only_a_short_markdown_file_with_a_new_name_is_taken() {
    let held = rules::new_file("f1", "Style.md", "Use tabs.");
    let others = [&held];
    let check = |name: &str, content: &str| rules::file_problem(name, content, &others);
    assert_eq!(check("a.txt", "x"), Some(FileProblem::NotMarkdown));
    assert_eq!(check("a.md", " \n"), Some(FileProblem::Empty));
    assert_eq!(
        check("a.md", &"x".repeat(FILE_MAX + 1)),
        Some(FileProblem::TooLong)
    );
    assert_eq!(check("style.MD", "x"), Some(FileProblem::NameTaken));
    assert_eq!(check("b.markdown", "x"), None);
    assert_eq!(held["sending"], "always");
    let long = rules::new_file("f2", "Long.md", &"x".repeat(2_001));
    assert_eq!(long["sending"], "when-needed");
}

#[gpui_kit::test]
fn a_rule_is_typed_and_taken_away(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let workspace = cx.new(|_| recorded_workspace());
    let (panel, cx) = cx.add_window_view(|_, cx| RulesPanel::new(workspace, TEAM.into(), cx));
    let texts = |panel: &RulesPanel, cx: &App| -> Vec<String> {
        panel
            .items(RULES, cx)
            .iter()
            .map(|rule| text(rule, "text").to_owned())
            .collect()
    };
    let before = panel.read_with(cx, |panel, cx| texts(panel, cx));
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("rule-add", cx);
    });
    for key in ["enter", "escape"] {
        cx.update(|window, cx| {
            window.render_frame(cx);
            if key == "enter" {
                window.input("Write in plain words", cx);
            }
        });
        cx.update(|window, cx| {
            window.render_frame(cx);
            window.press(key, cx);
        });
    }
    panel.read_with(cx, |panel, cx| {
        assert!(panel.typing.is_none());
        assert_eq!(
            texts(panel, cx).last().map(String::as_str),
            Some("Write in plain words")
        );
    });
    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| panel.remove(RULES, "rule-1", "", cx));
    });
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("agents-toast-action", cx);
    });
    panel.read_with(cx, |panel, cx| {
        assert_eq!(texts(panel, cx)[..before.len()], before[..]);
    });
}
