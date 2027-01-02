use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use core::prelude::v1::test;
use gpui_kit::component::input::Enter;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::*;
use ortres_client::connection::{ConnectionStatus, RpcError, RpcStream};
use ortres_client::store::Row;
use ortres_client::supervisor::reducer::{
    ConnectionAttemptError, ConnectionTransientReason, NetworkStatus, SupervisorConnectionPhase,
    SupervisorConnectionState,
};
use ortres_shared::assistant_citations::AssistantCitation;
use ortres_shared::composer_context_legacy::upgrade_legacy_context_message::format_composer_context_reference;
use serde_json::{Value, json};

use super::draft::used_contexts;
use super::recorded::{self, composer, config, connect, question, working, write};
use super::state::{BoxId, Composer, Part};
use super::strings as copy;
use super::submit::length_notice;
use super::view::enter_sends;
use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};
use crate::live::Live;
use crate::screens::thread::draft_id;
use crate::theme::{Theme, apply_to_gpui_kit};

/// Opens a window that draws `lists` with its message box.
fn window(
    lists: Option<Value>,
    cx: &mut TestAppContext,
) -> (Entity<Composer>, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_to_gpui_kit(&Theme::light(), cx);
    });
    let held = std::rc::Rc::new(std::cell::RefCell::new(None));
    let opening = cx.update(|cx| {
        let held = held.clone();
        gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
            let made = composer(lists.as_ref(), window, cx);
            *held.borrow_mut() = Some(made.clone());
            let part = Part::of(made, Composer::draw_composer, cx);
            cx.new(|_| Shown(part))
        })
    });
    cx.run_until_parked();
    drop(opening);
    let made = held.borrow_mut().take().unwrap();
    let handle = cx.update(|cx| cx.windows()[0]);
    (made, VisualTestContext::from_window(handle, cx).into_mut())
}

struct Shown(AnyView);

impl Render for Shown {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.0.clone())
    }
}

fn text(composer: &Entity<Composer>, cx: &mut VisualTestContext) -> String {
    composer.read_with(cx, |composer, cx| {
        composer.active_draft().unwrap().text(cx).to_string()
    })
}

#[test]
fn enter_follows_the_send_shortcut() {
    let enter = |secondary, shift| Enter { secondary, shift };
    let (plain, shift, command) = (enter(false, false), enter(false, true), enter(true, false));
    assert!(enter_sends(None, &plain, "a"));
    assert!(!enter_sends(None, &shift, "a"));
    assert!(!enter_sends(Some("mod-enter"), &plain, "a"));
    assert!(enter_sends(Some("mod-enter"), &command, "a"));
    assert!(enter_sends(Some("mod-enter-multiline"), &plain, "a"));
    assert!(!enter_sends(Some("mod-enter-multiline"), &plain, "a\nb"));
}

#[test]
fn a_prompt_over_the_limit_says_by_how_much() {
    assert!(length_notice(&"a".repeat(120_000)).is_none());
    let notice = length_notice(&"a".repeat(120_002)).unwrap();
    assert!(
        notice
            .title
            .contains("2 characters over the 120,000-character limit")
    );
}

#[gpui_kit::test]
fn a_long_model_name_stays_between_the_buttons_of_a_narrow_box(cx: &mut TestAppContext) {
    let mut config = config();
    config["providers"][0]["models"][0]["name"] =
        json!("a-provider/with-a-very-long-name/of-a-model-v4.1-flash-1214-free");
    cx.update(|cx| connect(config, cx).unwrap());
    let (_composer, cx) = window(None, cx);
    for width in [900., 420.] {
        cx.simulate_resize(size(px(width), px(600.)));
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.render_frame(cx);
            let attach = window.find("composer-attach").bounds();
            let model = window.find("composer-model").bounds();
            let send = window.find("composer-send").bounds();
            assert!(model.left() >= attach.right(), "{model:?} over {attach:?}");
            assert!(model.right() <= send.left(), "{model:?} over {send:?}");
        });
    }
}

#[gpui_kit::test]
fn a_failed_send_keeps_the_text_and_says_why(cx: &mut TestAppContext) {
    cx.update(|cx| connect(config(), cx).unwrap());
    let (composer, cx) = window(Some(json!({})), cx);
    cx.simulate_input("hello");
    assert_eq!(text(&composer, cx), "hello");
    // The recorded server has no connection to send a message over.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(text(&composer, cx), "hello");
    composer.read_with(cx, |composer, _| {
        let draft = composer.active_draft().unwrap();
        assert!(draft.sending.is_none());
        assert!(draft.notice.as_ref().unwrap().is_error);
    });
}

#[gpui_kit::test]
fn without_a_server_nothing_leaves_the_box(cx: &mut TestAppContext) {
    let (composer, cx) = window(Some(json!({})), cx);
    cx.simulate_input("hello");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(text(&composer, cx), "hello");
}

#[gpui_kit::test]
fn a_new_thread_starts_with_the_first_message_and_empties_the_box(cx: &mut TestAppContext) {
    let server = cx.update(|cx| connect(config(), cx).unwrap());
    let (composer, cx) = window(None, cx);
    cx.simulate_input("build it");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let launches = server.calls("orchestration.launchThread");
    assert_eq!(launches.len(), 1, "{launches:?}");
    assert!(launches[0].to_string().contains("build it"));
    assert!(launches[0].to_string().contains("\"opus\""));
    assert_eq!(text(&composer, cx), "");
}

#[gpui_kit::test]
fn a_message_sent_again_makes_the_same_thread_and_the_next_one_another(cx: &mut TestAppContext) {
    let server = cx.update(|cx| connect(config(), cx).unwrap());
    let draft = cx.update(draft_id::current).unwrap();
    server.refuse_once("orchestration.launchThread");
    let (_composer, cx) = window(None, cx);
    cx.simulate_input("build it");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.simulate_input("and another");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let launches = server.calls("orchestration.launchThread");
    let ids: Vec<&str> = launches
        .iter()
        .filter_map(|launch| launch["threadId"].as_str())
        .collect();
    assert_eq!(ids.len(), 3, "{launches:?}");
    assert_eq!(ids[..2], [draft.as_str(), draft.as_str()]);
    assert_ne!(ids[2], draft);
}

#[gpui_kit::test]
fn clear_makes_the_next_message_start_afresh(cx: &mut TestAppContext) {
    cx.update(|cx| connect(config(), cx).unwrap());
    let lists = json!({ "messages": [{ "id": "m", "text": "before" }] });
    let (composer, cx) = window(Some(lists), cx);
    cx.update(|window, cx| {
        write(&composer, "/clear", window, cx);
        composer.update(cx, |composer, cx| composer.submit(false, window, cx));
    });
    assert_eq!(text(&composer, cx), "");
    composer.read_with(cx, |composer, _| {
        assert!(composer.drafts[&BoxId::Thread].fresh_session);
    });
}

#[gpui_kit::test]
fn a_quoted_selection_is_a_citation_in_the_box(cx: &mut TestAppContext) {
    cx.update(|cx| connect(config(), cx).unwrap());
    let (composer, cx) = window(None, cx);
    cx.update(|window, cx| {
        let citation = AssistantCitation {
            version: 1,
            environment_id: "env".to_owned(),
            thread_id: "t".to_owned(),
            message_id: "m".to_owned(),
            text: "important sentence".to_owned(),
            comment: None,
            start: 0,
            end: 18,
            prefix: String::new(),
            suffix: String::new(),
        };
        composer.update(cx, |composer, cx| {
            composer.quote_citation(citation, window, cx);
        });
    });
    let text = text(&composer, cx);
    assert!(text.starts_with("[Assistant quote](t3-citation://v1/env/t/m?"));
    assert!(text.ends_with(") "));
}

#[gpui_kit::test]
fn rewinding_restores_every_context_record_with_a_chip(cx: &mut TestAppContext) {
    cx.update(|cx| connect(config(), cx).unwrap());
    let (composer, cx) = window(Some(json!({})), cx);
    let records = vec![
        json!({"version": 1, "kind": "thread", "contextId": "thread_t", "label": "Thread T"}),
        json!({"version": 1, "kind": "environment", "contextId": "environment_e", "label": "Build box"}),
        json!({"version": 1, "kind": "terminal", "contextId": "terminal_t", "label": "Terminal lines 1-2"}),
        json!({"version": 1, "kind": "review-comment", "contextId": "review-comment_r", "label": "#7"}),
        json!({"version": 1, "kind": "preview-annotation", "contextId": "preview-annotation_p", "label": "Note"}),
        json!({"version": 1, "kind": "image", "contextId": "image_i", "label": "shot.png", "attachmentId": "i"}),
        json!({"version": 1, "kind": "file", "contextId": "file_f", "label": "notes.txt", "attachmentId": "f"}),
    ];
    let response = json!({
        "version": 1,
        "kind": "response",
        "contextId": "response_m",
        "label": "Quote",
        "itemId": "item-1",
        "citation": {"version": 1, "text": "Quote", "start": 0, "end": 5},
    });
    let links: Vec<String> = records
        .iter()
        .map(format_composer_context_reference)
        .collect();
    let expected = format!("Review {}", links.join(" "));
    let reply_link = format_composer_context_reference(&response);
    let mut all = records.clone();
    all.push(response.clone());
    let message = Row::from(json!({
        "messageId": "m",
        "text": format!("{reply_link} {expected}"),
        "context": { "version": 1, "records": all },
    }));
    composer.update_in(cx, |composer, window, cx| {
        composer.restore_rewound(&message, Vec::new(), window, cx);
    });
    assert_eq!(text(&composer, cx), expected);
    composer.read_with(cx, |composer, cx| {
        let draft = &composer.drafts[&BoxId::Thread];
        let ids: Vec<&str> = draft
            .contexts
            .iter()
            .filter_map(|record| record["contextId"].as_str())
            .collect();
        let expected_ids: Vec<&str> = records
            .iter()
            .map(|record| record["contextId"].as_str().unwrap())
            .collect();
        assert_eq!(ids, expected_ids);
        let sent = used_contexts(&draft.contexts, &draft.text(cx));
        let sent_ids: Vec<&str> = sent
            .iter()
            .filter_map(|record| record["contextId"].as_str())
            .collect();
        assert_eq!(sent_ids, expected_ids);
        assert_eq!(draft.reply_to.as_ref(), Some(&response));
    });
}

#[gpui_kit::test]
fn a_question_has_its_own_text(cx: &mut TestAppContext) {
    cx.update(|cx| connect(config(), cx).unwrap());
    let (composer, cx) = window(Some(json!({})), cx);
    cx.simulate_input("my draft");
    cx.update(|window, cx| {
        composer.update(cx, |composer, cx| {
            // The typing guard holds a question back while the user types.
            composer.requests.focus(false);
            let shell = composer.shell.clone();
            composer.read(Some(recorded::thread(&question())), shell, window, cx);
        });
    });
    composer.read_with(cx, |composer, cx| {
        assert_ne!(composer.active_box(), BoxId::Thread);
        assert_eq!(composer.active_draft().unwrap().text(cx), "");
        assert_eq!(composer.drafts[&BoxId::Thread].text(cx), "my draft");
    });
}

#[gpui_kit::test]
fn the_box_draws_while_a_turn_runs(cx: &mut TestAppContext) {
    cx.update(|cx| connect(config(), cx).unwrap());
    let (composer, cx) = window(Some(working()), cx);
    composer.read_with(cx, |composer, _| assert!(composer.info.running));
}

#[gpui_kit::test]
fn the_keys_pick_a_model_and_then_its_effort(cx: &mut TestAppContext) {
    cx.update(|cx| connect(config(), cx).unwrap());
    let (composer, cx) = window(None, cx);
    composer.update_in(cx, |composer, window, cx| composer.open_models(window, cx));
    cx.run_until_parked();
    // The favourite is highlighted; its effort starts at the default, "Medium".
    cx.simulate_keystrokes("right down enter");
    composer.update(cx, |composer, _| {
        assert_eq!(
            composer.picks.model,
            Some(json!({ "instanceId": "claudeAgent", "model": "sonnet",
                "options": [{ "id": "effort", "value": "high" }] }))
        );
        assert!(composer.popup.is_some());
    });
    cx.simulate_keystrokes("left escape");
    composer.update(cx, |composer, _| assert!(composer.popup.is_none()));
}

#[gpui_kit::test]
fn a_discarded_draft_comes_back_with_its_text_attachments_and_contexts(cx: &mut TestAppContext) {
    cx.update(|cx| connect(config(), cx).unwrap());
    let (composer, cx) = window(None, cx);
    cx.update(|window, cx| {
        super::state::hold(&composer, window, cx);
        write(&composer, "keep this", window, cx);
        composer.update(cx, |composer, _| {
            let draft = composer.drafts.get_mut(&BoxId::Thread).unwrap();
            draft.attachments.push(super::draft::DraftAttachment {
                id: 1,
                is_image: false,
                name: "notes.txt".into(),
                mime_type: "text/plain".into(),
                bytes: Arc::new(b"notes".to_vec()),
                pasted_text: false,
                preview: None,
                stored: None,
            });
            draft.contexts.push(json!({
                "kind": "file", "contextId": "file_1", "label": "notes.txt",
                "path": "/work/notes.txt",
            }));
        });
    });
    let discarded = cx.update(|window, cx| {
        let discarded =
            super::state::discard_with_undo("", "", window, cx).expect("the draft is discarded");
        composer.read_with(cx, |composer, cx| {
            let draft = composer.drafts.get(&BoxId::Thread).unwrap();
            assert_eq!(draft.text(cx), "");
            assert!(draft.attachments.is_empty());
            assert!(draft.contexts.is_empty());
        });
        discarded
    });
    cx.update(|window, cx| {
        assert!(super::state::apply_discarded(discarded, window, cx).is_ok());
    });
    composer.read_with(cx, |composer, cx| {
        let draft = composer.drafts.get(&BoxId::Thread).unwrap();
        assert_eq!(draft.text(cx), "keep this");
        assert_eq!(draft.attachments.len(), 1);
        assert_eq!(draft.attachments[0].name, "notes.txt");
        assert_eq!(draft.contexts[0]["contextId"], "file_1");
    });
}

#[gpui_kit::test]
fn undoing_a_discarded_draft_keeps_a_newer_message(cx: &mut TestAppContext) {
    cx.update(|cx| connect(config(), cx).unwrap());
    let (composer, cx) = window(None, cx);
    cx.update(|window, cx| {
        super::state::hold(&composer, window, cx);
        write(&composer, "old", window, cx);
    });
    let discarded =
        cx.update(|window, cx| super::state::discard_with_undo("", "", window, cx).unwrap());
    cx.update(|window, cx| write(&composer, "new", window, cx));
    cx.update(|window, cx| {
        assert!(super::state::apply_discarded(discarded, window, cx).is_err());
    });
    assert_eq!(text(&composer, cx), "new");
}

#[gpui_kit::test]
fn the_effort_shortcut_opens_the_choices_on_a_new_thread(cx: &mut TestAppContext) {
    cx.update(|cx| connect(config(), cx).unwrap());
    let (composer, cx) = window(None, cx);
    composer.update_in(cx, |composer, window, cx| {
        composer.run_command("composer.effort", window, cx);
    });
    composer.read_with(cx, |composer, _| {
        assert!(
            composer
                .popup
                .as_ref()
                .is_some_and(|popup| popup.kind == super::popup::PopupKind::Effort)
        );
    });
}

#[gpui_kit::test]
fn the_effort_shortcut_opens_the_choices_on_a_thread(cx: &mut TestAppContext) {
    cx.update(|cx| connect(config(), cx).unwrap());
    let (composer, cx) = window(Some(json!({})), cx);
    composer.update_in(cx, |composer, window, cx| {
        composer.run_command("composer.effort", window, cx);
    });
    composer.read_with(cx, |composer, _| {
        assert!(
            composer
                .popup
                .as_ref()
                .is_some_and(|popup| popup.kind == super::popup::PopupKind::Effort)
        );
    });
}

#[test]
fn a_handover_joins_what_the_box_holds() {
    use super::state::handed_text;
    let record = json!({"kind": "review-comment", "contextId": "review-comment_a", "label": "#7"});
    let link = "[#7](t3-context://v1/review-comment/review-comment_a)";
    let records = [record];
    assert_eq!(handed_text("", "", &records), format!("{link} "));
    let first = handed_text("Typed", "Explain this pull request.", &records);
    assert_eq!(
        first,
        format!("Typed\n\nExplain this pull request. {link} ")
    );
    assert_eq!(
        handed_text(&first, "Explain this pull request.", &records),
        first
    );
}

type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

/// A server that is gone, with a name and an error far longer than a narrow window.
struct Gone;

impl EnvironmentTransport for Gone {
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Offline {
            reason: "refused ".repeat(60),
            retry_at_ms: None,
        }
    }
    fn connection_state(&self) -> Option<SupervisorConnectionState> {
        Some(SupervisorConnectionState {
            desired: true,
            network: NetworkStatus::Offline,
            phase: SupervisorConnectionPhase::Offline,
            stage: None,
            attempt: 3,
            generation: 0,
            last_failure: Some(ConnectionAttemptError::Transient {
                reason: ConnectionTransientReason::Network,
                detail: "refused ".repeat(60),
            }),
            retry_at: None,
            refused_route_ids: Vec::new(),
        })
    }
    fn label(&self) -> Option<String> {
        Some("a-very-long-machine-name-".repeat(12))
    }
    fn call(&self, _: String, _: Value) -> Reply<Value> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
    fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
}

#[gpui_kit::test]
fn a_server_that_is_gone_is_a_card_inside_a_narrow_window(cx: &mut TestAppContext) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let data = Data::new(runtime.handle(), || {});
    data.add_transport(LOCAL_ENVIRONMENT, Arc::new(Gone), None);
    cx.update(|cx| cx.set_global(Live::with_data(Arc::new(data))));
    let (_composer, cx) = window(None, cx);
    cx.simulate_resize(size(px(420.), px(600.)));
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.render_frame(cx);
        for id in ["environment-unavailable", "environment-retry"] {
            let bounds = window.find(id).bounds();
            assert!(
                bounds.left() >= px(0.) && bounds.right() <= px(420.),
                "{bounds:?}"
            );
        }
    });
}

#[gpui_kit::test]
fn a_sent_thread_says_where_it_works_in_the_card_or_under_it(cx: &mut TestAppContext) {
    cx.update(|cx| connect(config(), cx).unwrap());
    let (composer, cx) = window(Some(json!({})), cx);
    let shown = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            window.render_frame(cx);
            let card = window.find("composer-card").bounds();
            if let Some(line) = window.try_find("composer-place") {
                let (line, surface) = (line.bounds(), window.find("composer").bounds());
                assert!(line.top() >= surface.bottom() && line.bottom() <= card.bottom());
            }
        });
        composer.update(cx, |composer, cx| {
            (
                composer.draw_place(cx).is_some(),
                composer.draw_strip(cx).is_some(),
            )
        })
    };
    cx.update(|_, cx| {
        let strip = crate::screens::thread::git::recorded_strip(false, cx);
        composer.update(cx, |composer, _| composer.strip = Some(strip));
    });
    assert_eq!(shown(cx), (true, false));
    cx.update(|_, cx| {
        let chosen = [("persistComposerContextStrip", json!(true))];
        crate::live::save_preferences(cx, &chosen).unwrap();
    });
    assert_eq!(shown(cx), (false, true));
}

#[gpui_kit::test]
fn the_model_button_starts_with_the_logo_of_its_provider(cx: &mut TestAppContext) {
    cx.update(|cx| connect(config(), cx).unwrap());
    let (_composer, cx) = window(None, cx);
    cx.update(|window, cx| {
        window.render_frame(cx);
        let button = window.find("composer-model").bounds();
        let logo = window.find("composer-model-logo").bounds();
        assert!(logo.left() >= button.left() && logo.right() < button.center().x);
        assert_eq!(logo.size, size(px(16.), px(16.)));
    });
}

#[gpui_kit::test]
fn what_was_typed_is_there_after_the_app_quits_and_starts_again(
    cx: &mut TestAppContext,
    restarted: &mut TestAppContext,
) {
    let folder =
        std::env::temp_dir().join(format!("ortres-composer-drafts-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("composer-drafts.json");
    let _ = std::fs::remove_file(&path);

    cx.update(|cx| super::state::keep_drafts(path.clone(), cx));
    let (first, window_of_first) = window(None, cx);
    window_of_first.update(|window, cx| {
        super::state::hold(&first, window, cx);
        write(&first, "half a thought", window, cx);
        first.update(cx, |composer, _| {
            composer.picks.model = Some(json!({ "instanceId": "claudeAgent", "model": "opus" }));
            composer.picks.runtime_mode = Some("approval-required".into());
        });
    });
    cx.update(|cx| cx.shutdown());

    restarted.update(|cx| super::state::keep_drafts(path.clone(), cx));
    let (second, window_of_second) = window(None, restarted);
    assert_eq!(text(&second, window_of_second), "half a thought");
    second.read_with(window_of_second, |composer, cx| {
        assert_eq!(composer.selection(cx).unwrap()["model"], "opus");
        assert_eq!(composer.runtime_mode(cx), "approval-required");
    });
    std::fs::remove_dir_all(&folder).unwrap();
}

#[gpui_kit::test]
fn text_typed_reaches_the_drafts_file_without_quitting(cx: &mut TestAppContext) {
    let folder =
        std::env::temp_dir().join(format!("ortres-composer-autosave-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("composer-drafts.json");

    cx.update(|cx| super::state::keep_drafts(path.clone(), cx));
    let (composer, window) = window(None, cx);
    window.update(|window, cx| {
        super::state::hold(&composer, window, cx);
        write(&composer, "half", window, cx);
    });
    // Typing restarts the wait; nothing is written before the pause is over.
    window.run_until_parked();
    assert!(!path.exists());
    window.update(|window, cx| write(&composer, " a thought", window, cx));
    window.executor().advance_clock(Duration::from_secs(1));
    window.run_until_parked();

    let stored: Vec<Value> =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0]["text"], "half a thought");
    std::fs::remove_dir_all(&folder).unwrap();
}

#[gpui_kit::test]
fn a_draft_that_cannot_be_written_reports_it(cx: &mut TestAppContext) {
    let root = std::env::temp_dir().join(format!(
        "ortres-composer-draft-error-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let blocked = root.join("blocked");
    let path = blocked.join("composer-drafts.json");
    cx.update(|cx| super::state::keep_drafts(path, cx));
    std::fs::write(&blocked, "not a folder").unwrap();

    let (composer, window) = window(None, cx);
    window.update(|window, cx| {
        super::state::hold(&composer, window, cx);
        write(&composer, "keep me", window, cx);
    });
    window.executor().advance_clock(Duration::from_secs(1));
    window.run_until_parked();

    composer.read_with(window, |composer, _| {
        let notice = composer
            .active_draft()
            .and_then(|draft| draft.notice.as_ref())
            .expect("the user is told the draft was not saved");
        assert!(notice.is_error);
        assert_eq!(notice.title.as_str(), copy::DRAFT_NOT_SAVED);
    });
    let _ = std::fs::remove_file(&blocked);
    let _ = std::fs::remove_dir_all(&root);
}
