//! Opening the list where the caret is, asking for what it shows, and writing what was picked.

use std::time::Duration;

use gpui_kit::*;
use ortres_shared::composer_trigger::{continue_composer_trigger, detect_composer_trigger};
use serde_json::{Value, json};

use super::{Choice, Place, Question};
use crate::data::Data;
use crate::screens::thread::composer::send::SendError;
use crate::screens::thread::composer::state::{BoxId, Composer, now_ms, preference};

/// `COMPOSER_PATH_SEARCH_LIMIT`
const PATH_SEARCH_LIMIT: u32 = 80;
/// `COMPOSER_PULL_REQUEST_LIST_LIMIT`
const PULL_REQUEST_LIST_LIMIT: u32 = 99;

async fn ask(data: &Data, question: &Question) -> Result<Value, SendError> {
    let commands = data.thread_commands()?;
    let answer = match question {
        Question::Files(target) => {
            commands
                .search_entries(&target.cwd, &target.query, PATH_SEARCH_LIMIT)
                .await
        }
        Question::PullRequests(target) => {
            let query = target.query.as_deref();
            commands
                .list_pull_requests(&target.project_id, query, PULL_REQUEST_LIST_LIMIT)
                .await
        }
        Question::PullRequest(target) => {
            commands
                .pull_request(&target.project_id, &target.repository, target.number)
                .await
        }
        Question::Scan(catalog, _) => {
            commands
                .refresh_provider(&catalog.instance_id, &catalog.cwd)
                .await
        }
    };
    Ok(answer?)
}

impl Composer {
    /// Reads the thread again for the list that is open.
    fn with_place<R>(&mut self, cx: &App, then: impl FnOnce(&mut Self, &Place<'_>) -> R) -> R {
        let config = self.config(cx);
        let (cwd, repository) = (self.cwd(), self.repository());
        let selection = self.selection(cx);
        let info = self.info.clone();
        let project = self.project.clone();
        let place = Place {
            config: config.as_ref(),
            cwd: cwd.as_deref(),
            instance_id: selection
                .as_ref()
                .and_then(|selection| selection.get("instanceId")?.as_str()),
            project_id: project.as_ref().map_or("", |project| project.id()),
            pull_requests: &info.pull_requests,
            repository: repository.as_deref(),
            show_skills: preference(cx, "showSkillsInSlashMenu") != Some(&Value::Bool(false)),
            can_start_fresh: self.can_start_fresh(cx),
            can_compact: self.thread_id().is_some() && self.active_box() == BoxId::Thread,
            compaction_blocked: self.compaction_blocked(cx),
        };
        then(self, &place)
    }

    /// Follows the caret with the menu.
    pub fn track_menu(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(draft) = self.active_draft() else {
            self.menu.leave();
            return;
        };
        let (text, cursor, editable) = {
            let input = draft.input.read(cx);
            let range = input.selected_range();
            let is_focused = input.focus_handle(cx).is_focused(window);
            (
                input.value(),
                range.start,
                range.is_empty() && is_focused && !input.is_composing(),
            )
        };
        let trigger = if editable {
            detect_composer_trigger(&text, cursor).or_else(|| {
                let active = self.menu.trigger.as_ref()?;
                continue_composer_trigger(active, &text, cursor, |query| {
                    self.menu.matches_path_query(query)
                })
            })
        } else {
            None
        };
        let was_open = self.menu.is_open();
        match trigger {
            Some(trigger) => {
                self.with_place(cx, |this, place| {
                    this.menu.track(trigger, place, now_ms());
                });
                self.poll_menu(cx);
            }
            None => self.menu.leave(),
        }
        if was_open || self.menu.is_open() {
            cx.notify();
        }
    }

    /// Asks what is due now, and comes back for the rest.
    fn poll_menu(&mut self, cx: &mut Context<Self>) {
        let config = self.config(cx);
        let (questions, next) = self.menu.poll(config.as_deref(), now_ms());
        if !questions.is_empty() {
            self.with_place(cx, |this, place| this.menu.rebuild(place));
        }
        for question in questions {
            let asked = question.clone();
            self.ask(
                cx,
                |data| async move { ask(&data, &asked).await },
                move |this, result, _, cx| {
                    let result = result.map_err(|error| error.to_string());
                    this.menu.receive(question, result, now_ms());
                    this.with_place(cx, |this, place| this.menu.rebuild(place));
                    this.poll_menu(cx);
                    cx.notify();
                },
            );
        }
        self.menu.wake = next.map(|wait| {
            let wait = Duration::from_millis(wait.max(1).unsigned_abs());
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |this, cx| {
                    this.poll_menu(cx);
                    cx.notify();
                });
            })
        });
    }

    /// Writes the highlighted item over what was typed.
    pub fn accept_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((trigger, choice)) = self.menu.accept() else {
            return;
        };
        let id = self.active_box();
        let cwd = self.cwd().unwrap_or_default();
        let (range, is_colon) = {
            let draft = self.draft(&id, window, cx);
            let text = draft.text(cx);
            // `extendReplacementRangeForTrailingSpace`
            let space = text
                .get(trigger.range_end..)
                .is_some_and(|rest| rest.starts_with(' '));
            let range = trigger.range_start..trigger.range_end + usize::from(space);
            let is_colon = text
                .get(trigger.range_start..trigger.range_end)
                .is_some_and(|typed| typed.starts_with(':'));
            (range, is_colon)
        };
        if is_colon && let Choice::Skill { path, .. } = &choice {
            let Some(path) = path.clone().filter(|path| !path.starts_with("acp://")) else {
                self.skill_missing(&id, window, cx);
                return;
            };
            let caret_range = range.clone();
            let read_id = id.clone();
            self.ask(
                cx,
                move |data| async move {
                    let request = json!({
                        "cwd": cwd,
                        "relativePath": path,
                        "allowMissing": true,
                    });
                    let file = data.call(None, "projects.readFile", request).await?;
                    Ok(ortres_client::provider_skills::provider_skill_instructions(
                        &file,
                    ))
                },
                move |this, result, window, cx| match result {
                    Ok(Some(instructions)) => {
                        let insertion = format!("{instructions}\n");
                        let caret = caret_range.start + insertion.len();
                        this.draft(&read_id, window, cx).replace(
                            caret_range,
                            &insertion,
                            caret,
                            window,
                            cx,
                        );
                        this.edited(&read_id, window, cx);
                        cx.notify();
                    }
                    _ => this.skill_missing(&read_id, window, cx),
                },
            );
            return;
        }
        let insertion = match &choice {
            Choice::Insert(text) | Choice::Refer { text, .. } | Choice::Skill { text, .. } => {
                format!("{text} ")
            }
            Choice::FreshSession | Choice::Compact | Choice::OpenModels => String::new(),
        };
        let caret = trigger.range_start + insertion.len();
        let draft = self.draft(&id, window, cx);
        draft.replace(range, &insertion, caret, window, cx);
        if let Choice::Refer { record, .. } = &choice {
            draft.add_context(record.clone());
        }
        self.edited(&id, window, cx);
        match choice {
            Choice::FreshSession => {
                self.draft(&BoxId::Thread, window, cx).fresh_session = true;
            }
            Choice::Compact => self.compact(window, cx),
            Choice::OpenModels => self.open_models(window, cx),
            Choice::Insert(_) | Choice::Skill { .. } | Choice::Refer { .. } => {}
        }
        cx.notify();
    }

    fn skill_missing(&mut self, id: &BoxId, window: &mut Window, cx: &mut Context<Self>) {
        self.menu.leave();
        let draft = self.draft(id, window, cx);
        draft.notice = Some(crate::screens::thread::composer::draft::Notice::error(
            "Could not read the skill file to paste it.",
        ));
        cx.notify();
    }
}
