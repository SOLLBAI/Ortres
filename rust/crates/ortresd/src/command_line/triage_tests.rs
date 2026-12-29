use pretty_assertions::assert_eq;

use super::super::tests::golden;
use super::*;

fn session() -> WriteTriageSessionResult {
    let folder = "$/home/userdata/triage/<session>";
    WriteTriageSessionResult {
        session_dir: folder.to_owned(),
        context_file_path: format!("{folder}/context.md"),
        prompt_file_path: format!("{folder}/triage-playbook.md"),
    }
}

#[test]
fn says_that_no_agent_is_there_as_node_does() {
    let golden = golden();
    let text = format!("{}\n", no_agent_text(&session()));
    assert_eq!(text, golden["triage"]["none"]);
    let missing = golden["triage"]["missing"].as_str().unwrap().to_owned();
    let chosen = choose(&[], Some("antigravity"));
    assert_eq!(chosen, Err(Failure::from(missing)));
}

#[test]
fn chooses_without_a_question_where_it_can() {
    let [claude, codex, _] = &AGENTS;
    assert_eq!(choose(&[], None), Ok(Choice::NoneInstalled));
    assert_eq!(choose(&[codex], None), Ok(Choice::Agent(codex)));
    assert_eq!(choose(&[claude, codex], None), Ok(Choice::Ask));
    let requested = choose(&[claude, codex], Some("codex"));
    assert_eq!(requested, Ok(Choice::Agent(codex)));
}

#[test]
fn asks_until_an_answer_fits() {
    let [claude, codex, _] = &AGENTS;
    let ask = |answers: &str| {
        let mut output = Vec::new();
        let picked = pick(&[claude, codex], &mut answers.as_bytes(), &mut output).unwrap();
        (picked, String::from_utf8(output).unwrap())
    };
    let question = "Run triage with:\n  [1] Claude Code\n  [2] Codex\n> ";
    assert_eq!(ask("3\n 2 \n"), (Some(codex), question.repeat(2)));
    assert_eq!(ask("CLAUDE\n").0, Some(claude));
    assert_eq!(ask("agy\n").0, None);
}

#[test]
fn says_how_to_go_on_after_a_failed_agent() {
    let text = failed_text(&AGENTS[2], 3, "$/user/.gemini", &session());
    let start = "\nAntigravity exited with code 3.\n\nAntigravity keeps its state in $/user/.gemini.\nIf that drive is out of space, free some up or set GEMINI_HOME to a folder on another drive.\n\nThe triage prompt and machine context were written to:\n";
    assert!(text.starts_with(start), "{text}");
    let end = "To retry, start `agy` yourself with any flags it suggested, or use any coding agent, and give it this prompt:\n";
    assert!(text.contains(end), "{text}");
}
