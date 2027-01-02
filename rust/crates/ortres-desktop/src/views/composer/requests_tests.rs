//! Approvals and questions, decided and answered with real clicks and keys.

use eframe::egui::Key;
use ortres_client::pending_user_input::{PendingUserInputOption, PendingUserInputQuestion};
use ortres_client::thread_commands::CommandError;
use ortres_client::thread_requests::{
    OptionDetail, PendingApproval, PendingThreadRequests, PendingUserInput, ThreadQuestion,
};
use serde_json::{Value, json};

use super::backend::{Reply, Response};
use super::tests::{Window, press, release, shows, text};

fn approval(id: &str) -> PendingApproval {
    PendingApproval {
        request_id: id.to_owned(),
        kind: "command".to_owned(),
        detail: Some(format!("rm {id}")),
        live: true,
        ..PendingApproval::default()
    }
}

fn question(id: &str, labels: &[&str]) -> ThreadQuestion {
    let options = labels.iter().map(|label| PendingUserInputOption {
        label: (*label).to_owned(),
        value: None,
    });
    ThreadQuestion {
        header: format!("Header {id}"),
        text: format!("What about {id}?"),
        details: vec![OptionDetail::default(); labels.len()],
        question: PendingUserInputQuestion {
            id: id.to_owned(),
            options: options.collect(),
            multi_select: Some(false),
            min_selections: None,
            max_selections: None,
            allow_custom_answer: None,
            initial_answer: None,
            required: None,
        },
    }
}

fn ask(window: &mut Window, questions: Vec<ThreadQuestion>) {
    window.info().requests.user_inputs = vec![PendingUserInput {
        request_id: "q".to_owned(),
        questions,
        answerable: true,
        dismissible: true,
        ..PendingUserInput::default()
    }];
    window.settle();
}

fn asking(questions: Vec<ThreadQuestion>) -> Window {
    let mut window = Window::new();
    ask(&mut window, questions);
    window
}

fn waiting(approvals: Vec<PendingApproval>) -> Window {
    let mut window = Window::new();
    let info = window.info();
    info.running = true;
    info.active_run = Some("run".to_owned());
    info.requests.approvals = approvals;
    window.settle();
    window
}

fn enter(window: &mut Window) {
    window.feed(vec![press(Key::Enter), release(Key::Enter)]);
}

/// The answers of the one response that went out.
fn answers(window: &Window) -> Value {
    let responses = window.backend.responses.borrow();
    assert_eq!(responses.len(), 1);
    let Response::Answers { answers, .. } = &responses[0].1 else {
        panic!("not answers");
    };
    Value::Object(answers.clone())
}

fn reply(window: &mut Window, result: Result<(), CommandError>) {
    let (request_id, response, mailbox) = window.backend.responses.borrow_mut().remove(0);
    let key = window.key();
    mailbox.post(Reply::Responded {
        key,
        request_id,
        kind: response.kind(),
        result,
    });
    window.settle();
}

fn decision(window: &Window) -> (String, String, Option<String>) {
    let responses = window.backend.responses.borrow();
    let (id, Response::Approval { decision, feedback }, _) = &responses[0] else {
        panic!("not a decision");
    };
    (id.clone(), decision.clone(), feedback.clone())
}

fn button(part: &str, request: &str) -> (&'static str, String, String) {
    ("approval", part.to_owned(), request.to_owned())
}

#[test]
fn a_click_decides_an_approval_once() {
    let mut window = waiting(vec![approval("a"), approval("b")]);
    let output = window.settle();
    assert!(shows(&output, "Command approval") && shows(&output, "rm a"));
    assert!(shows(&output, "Waiting for approval"));
    window.click(button("accept", "a"));
    let accepted = ("a".to_owned(), "accept".to_owned(), None);
    assert_eq!(decision(&window), accepted);
    // Its buttons are off while the decision is on its way.
    window.click(button("decline", "a"));
    assert_eq!(window.backend.responses.borrow().len(), 1);
    reply(&mut window, Err(CommandError::NotConnected));
    assert!(
        window
            .notice()
            .starts_with("Failed to submit approval decision.")
    );
    window.click(button("decline", "b"));
    let declined = ("b".to_owned(), "decline".to_owned(), None);
    assert_eq!(decision(&window), declined);
}

#[test]
fn the_other_choices_are_in_a_menu() {
    let mut window = waiting(vec![approval("a")]);
    window.click(button("more", "a"));
    window.click(button("acceptForSession", "a"));
    assert_eq!(decision(&window).1, "acceptForSession");
}

#[test]
fn an_approval_without_its_provider_cannot_be_decided() {
    let mut gone = approval("a");
    gone.live = false;
    let mut window = waiting(vec![gone]);
    let output = window.settle();
    assert!(shows(&output, "Provider process is gone."));
    assert!(!shows(&output, "Approve"));
    // There is nothing to decline either.
    window.feed(vec![text("tiếp tục")]);
    enter(&mut window);
    assert!(window.backend.declines.borrow().is_empty());
    assert_eq!(window.sent(), ["tiếp tục"]);
}

#[test]
fn a_message_declines_what_waits_and_then_goes_out() {
    let mut window = waiting(vec![approval("a"), approval("b")]);
    let output = window.settle();
    assert!(shows(
        &output,
        "Send a message to decline and redirect the agent"
    ));
    window.feed(vec![text("làm khác đi")]);
    enter(&mut window);
    assert!(window.sent().is_empty());
    enter(&mut window);
    let (ids, mailbox) = window.backend.declines.borrow_mut().remove(0);
    assert_eq!(ids, ["a", "b"]);
    assert!(window.backend.declines.borrow().is_empty());
    let key = window.key();
    mailbox.post(Reply::Declined {
        key,
        result: Ok(()),
    });
    window.settle();
    assert_eq!(window.sent(), ["làm khác đi"]);
    assert_eq!(window.draft().text, "");
}

#[test]
fn a_message_changed_while_declining_stays_in_the_box() {
    for (result, notice) in [
        (Ok(()), "Approval declined. Your message changed"),
        (
            Err(CommandError::NotConnected),
            "Failed to submit approval decision.",
        ),
    ] {
        let mut window = waiting(vec![approval("a")]);
        window.feed(vec![text("một")]);
        enter(&mut window);
        window.feed(vec![text(" hai")]);
        let (_, mailbox) = window.backend.declines.borrow_mut().remove(0);
        let key = window.key();
        mailbox.post(Reply::Declined { key, result });
        window.settle();
        assert!(window.sent().is_empty());
        assert_eq!(window.draft().text, "một hai");
        assert!(window.notice().starts_with(notice), "{}", window.notice());
    }
}

#[test]
fn an_approval_that_takes_feedback_gets_the_message() {
    let mut takes_feedback = approval("a");
    takes_feedback.supports_feedback = true;
    let mut window = waiting(vec![takes_feedback, approval("b")]);
    let output = window.settle();
    assert!(shows(&output, "Send feedback to decline this request"));
    window.feed(vec![text(" an toàn hơn ")]);
    enter(&mut window);
    let feedback = Some("an toàn hơn".to_owned());
    assert_eq!(
        decision(&window),
        ("a".to_owned(), "decline".to_owned(), feedback)
    );
    reply(&mut window, Err(CommandError::NotConnected));
    assert_eq!(window.draft().text, " an toàn hơn ");
    enter(&mut window);
    reply(&mut window, Ok(()));
    assert_eq!(window.draft().text, "");
    assert!(window.sent().is_empty() && window.backend.declines.borrow().is_empty());
}

#[test]
fn picking_options_walks_through_the_questions_and_sends_the_answers() {
    let mut window = asking(vec![
        question("one", &["Đỏ", "Xanh"]),
        question("two", &["Có", "Không"]),
    ]);
    let output = window.settle();
    assert!(shows(&output, "What about one?") && shows(&output, "1/2"));
    window.click(("question-option", 1usize));
    window.wait(0.3);
    let output = window.settle();
    assert!(shows(&output, "What about two?") && shows(&output, "2/2"));
    // Back and forth keeps the answer.
    window.click("question-previous".to_owned());
    window.click("question-next".to_owned());
    window.click("question-next".to_owned());
    assert!(window.backend.responses.borrow().is_empty());
    window.click(("question-option", 0usize));
    window.wait(0.3);
    assert_eq!(answers(&window), json!({"one": "Xanh", "two": "Có"}));
    // Nothing goes out twice.
    window.click(("question-option", 1usize));
    window.wait(0.3);
    assert_eq!(answers(&window), json!({"one": "Xanh", "two": "Có"}));
    let output = window.settle();
    assert!(shows(&output, "Submitting..."));
    reply(&mut window, Ok(()));
    window.info().requests = PendingThreadRequests::default();
    window.settle();
    assert_eq!(window.composer.active_key(), window.key());
}

#[test]
fn a_typed_answer_leaves_the_draft_of_the_thread_alone() {
    let mut window = Window::new();
    window.feed(vec![text("nháp")]);
    window.wait(2.0);
    ask(&mut window, vec![question("one", &["A"])]);
    window.feed(vec![text(" tự viết ")]);
    let output = window.settle();
    assert!(shows(&output, "Submit answer"));
    enter(&mut window);
    assert_eq!(answers(&window), json!({"one": "tự viết"}));
    reply(&mut window, Err(CommandError::NotConnected));
    let key = window.composer.active_key();
    assert_eq!(window.composer.drafts[&key].text, " tự viết ");
    assert!(window.composer.drafts[&key].notice.is_some());
    // Answered from another device.
    window.info().requests = PendingThreadRequests::default();
    window.settle();
    assert_eq!(window.draft().text, "nháp");
    window.feed(vec![text("!")]);
    assert_eq!(window.draft().text, "nháp!");
}

#[test]
fn an_option_sets_typed_text_aside() {
    let mut window = asking(vec![question("one", &["A", "B"])]);
    window.feed(vec![text("đổi cả tên")]);
    window.click(("question-option", 0usize));
    window.wait(0.3);
    assert_eq!(answers(&window), json!({"one": "A"}));
    assert_eq!(window.draft().text, "đổi cả tên");
}

#[test]
fn text_for_a_question_that_was_stopped_goes_to_the_thread() {
    let mut window = asking(vec![question("one", &[])]);
    window.feed(vec![text("chưa gửi")]);
    window.info().requests = PendingThreadRequests {
        unanswered: vec!["q".to_owned()],
        ..PendingThreadRequests::default()
    };
    window.settle();
    assert_eq!(window.draft().text, "chưa gửi");
}

#[test]
fn a_suggested_answer_can_be_edited_or_emptied() {
    let mut suggested = question("one", &[]);
    suggested.question.initial_answer = Some("Đề xuất".to_owned());
    let mut window = asking(vec![suggested]);
    window.feed(vec![press(Key::End), text("!")]);
    enter(&mut window);
    assert_eq!(answers(&window), json!({"one": "Đề xuất!"}));
    reply(&mut window, Err(CommandError::NotConnected));
    let key = window.composer.active_key();
    // Emptied drafts do not outlive a visit to another thread.
    window.composer.drafts.remove(&key);
    enter(&mut window);
    assert_eq!(answers(&window), json!({"one": ""}));
}

#[test]
fn number_keys_pick_options_when_the_box_takes_no_text() {
    let mut choices = question("one", &["A", "B"]);
    choices.question.allow_custom_answer = Some(false);
    choices.question.multi_select = Some(true);
    let mut window = asking(vec![choices]);
    let output = window.settle();
    assert!(shows(&output, "Choose an option above"));
    window.feed(vec![press(Key::Num2), text("2"), release(Key::Num2)]);
    window.feed(vec![press(Key::Num1), text("1"), release(Key::Num1)]);
    // Folded away, the keys do nothing.
    window.click("question-fold".to_owned());
    window.feed(vec![press(Key::Num1), text("1"), release(Key::Num1)]);
    window.click("question-fold".to_owned());
    window.click("question-next".to_owned());
    assert_eq!(answers(&window), json!({"one": ["B", "A"]}));
}

#[test]
fn a_question_can_be_dismissed() {
    let mut window = asking(vec![question("one", &["A"])]);
    window.click("question-dismiss".to_owned());
    let responses = window.backend.responses.borrow();
    assert!(matches!(responses[0].1, Response::Dismiss));
}

#[test]
fn a_request_that_arrives_while_typing_waits_for_a_pause() {
    let mut window = Window::new();
    window.feed(vec![text("đang gõ")]);
    ask(&mut window, vec![question("one", &["A"])]);
    let output = window.settle();
    assert!(!shows(&output, "What about one?"));
    enter(&mut window);
    assert_eq!(window.sent(), ["đang gõ"]);
    let output = window.settle();
    assert!(shows(&output, "What about one?"));
}
