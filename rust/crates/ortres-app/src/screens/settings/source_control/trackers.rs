//! Issue trackers that are no host of repositories: `IssueTrackerSettings.tsx`.

use gpui_kit::assets::IconName;
use gpui_kit::*;
use serde_json::{Map, Value, json};

use super::rules::{self, Dot};
use super::{SourceControlScreen, controls, copy, item_row, link, name_line, skeleton, small};
use crate::live;
use crate::screens::settings::connected::{TextField, flag, list, row_input, text};
use crate::screens::settings::fields::{Place, Stored};
use crate::theme::Theme;
use crate::ui::{
    Badge, BadgeSize, BadgeVariant, Button, ButtonSize, ButtonVariant, Choice, IconButton,
    SettingsRow, SettingsSection,
};

fn word<'a>(value: &'a Value, key: &str) -> &'a str {
    text(value, key).unwrap_or_default()
}

/// Which credential a field is for: the one of the row, or the one of an account to add.
#[derive(Clone, Copy, PartialEq, Eq)]
enum For {
    Row,
    NewAccount,
}

impl For {
    fn key(self, part: &str, id: &str) -> String {
        let of = if self == Self::Row {
            "tracker"
        } else {
            "added"
        };
        format!("{of}-{part}:{id}")
    }
}

impl SourceControlScreen {
    pub(super) fn load_trackers(&mut self, cx: &mut Context<Self>) {
        if self.recorded.is_some() {
            return;
        }
        self.trackers.is_pending = true;
        live::call(
            cx,
            "issueTrackers.list",
            json!({}),
            |this: &mut Self, result, cx| {
                this.trackers.is_pending = false;
                match result {
                    Ok(answer) => {
                        this.trackers.answer = Some(answer);
                        this.trackers.error = None;
                    }
                    Err(error) => this.trackers.error = Some(error.to_string()),
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    /// Changes one tracker account, then reads the list again.
    fn change_tracker(
        &mut self,
        id: String,
        method: &'static str,
        input: Value,
        cx: &mut Context<Self>,
    ) {
        self.saving.insert(id.clone());
        self.tracker_errors.remove(&id);
        live::call(cx, method, input, move |this: &mut Self, result, cx| {
            this.saving.remove(&id);
            match result {
                Ok(_) => {
                    this.adding_account.remove(&id);
                    this.form.forget(&For::NewAccount.key("url", &id));
                    this.form.forget(&For::NewAccount.key("token", &id));
                }
                Err(error) => {
                    this.tracker_errors.insert(id, error.to_string());
                }
            }
            this.load_trackers(cx);
        });
        cx.notify();
    }

    fn connect(&mut self, tracker: &Value, goal: For, token: &str, cx: &mut Context<Self>) {
        let id = rules::tracker_id(tracker);
        let token = token.trim();
        if token.is_empty() {
            return;
        }
        let mut input = json!({ "tracker": tracker["tracker"], "token": token });
        if flag(tracker, "requiresBaseUrl") == Some(true) {
            let url = self.form.value(&goal.key("url", &id), cx);
            if url.trim().is_empty() {
                let error = copy::enter_url_first(word(tracker, "displayName"));
                self.tracker_errors.insert(id, error);
                cx.notify();
                return;
            }
            input["baseUrl"] = json!(url.trim());
        }
        if goal == For::NewAccount {
            input["addAccount"] = json!(true);
        } else if let Some(account) = text(tracker, "accountId") {
            input["accountId"] = json!(account);
        }
        self.change_tracker(id, "issueTrackers.connect", input, cx);
    }

    pub(super) fn tracker_section(
        &mut self,
        stored: &Stored,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<SettingsSection> {
        let section = SettingsSection::new("issue-trackers", copy::ISSUE_TRACKERS);
        let Some(answer) = self.trackers.answer.clone() else {
            let Some(error) = &self.trackers.error else {
                return Some(skeleton("issue-trackers", copy::ISSUE_TRACKERS));
            };
            let retry = Button::new("retry-trackers")
                .label(copy::RETRY)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .loading(self.trackers.is_pending)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.load_trackers(cx)));
            return Some(
                section.child(
                    SettingsRow::new("trackers-failed", copy::TRACKERS_FAILED)
                        .description(error.clone())
                        .control(retry),
                ),
            );
        };
        let bindings = rules::bindings(&answer);
        let takes_accounts = stored.config.as_ref().is_some_and(|config| {
            let capabilities = &config["environment"]["capabilities"];
            flag(capabilities, "issueTrackerAccounts") == Some(true)
        });
        let trackers = rules::trackers(&answer);
        if trackers.is_empty() {
            return None;
        }
        let mut section = section;
        for tracker in trackers {
            // Another account is added from the row of the first one.
            let has_added = list(&answer, "accounts")
                .iter()
                .any(|account| text(account, "tracker") == text(tracker, "tracker"));
            let can_add = takes_accounts
                && text(tracker, "accountId").is_none()
                && (rules::is_connected(tracker) || has_added);
            let is_locked = stored.is_locked(Place::Server);
            section = section.child(self.tracker_row(
                tracker,
                &bindings,
                (can_add, is_locked),
                theme,
                window,
                cx,
            ));
        }
        Some(section)
    }

    fn tracker_row(
        &mut self,
        tracker: &Value,
        bindings: &Map<String, Value>,
        (can_add, is_locked): (bool, bool),
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = rules::tracker_id(tracker);
        let name = word(tracker, "displayName");
        let is_connected = rules::is_connected(tracker);
        let is_usable = is_connected && text(tracker, "account").is_some();
        let is_open = self.open.contains(&id);
        let dot = if is_usable { Dot::Good } else { Dot::Muted };
        let kind = id.split('/').next().unwrap_or_default();
        let title = name_line(kind, IconName::CircleDot, dot, name, theme)
            .children(
                text(tracker, "workspace")
                    .map(|workspace| small(theme).child(workspace.to_owned())),
            )
            .children((is_connected && !is_usable).then(|| {
                Badge::new(format!("rejected-{id}"), copy::CREDENTIAL_REJECTED)
                    .variant(BadgeVariant::Destructive)
                    .size(BadgeSize::Sm)
            }));
        let head = item_row()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(title)
                    .child(small(theme).child(rules::tracker_summary(tracker, bindings))),
            )
            .child(self.details_button(&id, name, is_open, cx));
        if !is_open {
            return div().child(head);
        }
        let is_locked = is_locked || self.saving.contains(&id);
        let mut rows = self.credential_rows(tracker, For::Row, is_locked, window, cx);
        if is_usable {
            rows.extend(self.project_rows(tracker, bindings, is_locked, cx));
        }
        if can_add && self.adding_account.contains(&id) {
            rows.extend(self.credential_rows(tracker, For::NewAccount, is_locked, window, cx));
        } else if can_add {
            let key = id.clone();
            let add = Button::new(format!("add-account-{id}"))
                .label(copy::ADD_ACCOUNT)
                .icon(IconName::Plus)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .disabled(is_locked)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.adding_account.insert(key.clone());
                    cx.notify();
                }));
            rows.push(
                SettingsRow::new(format!("another-{id}"), copy::ANOTHER_ACCOUNT)
                    .description(copy::second_account(name))
                    .control(add),
            );
        }
        let failure = self.tracker_errors.get(&id).map(|error| {
            div()
                .px_4()
                .pb_3()
                .text_xs()
                .text_color(theme.colors.destructive)
                .child(error.clone())
        });
        div().child(head).children(rows).children(failure)
    }

    fn credential_rows(
        &mut self,
        tracker: &Value,
        goal: For,
        is_locked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<SettingsRow> {
        let id = rules::tracker_id(tracker);
        let name = word(tracker, "displayName").to_owned();
        let is_connected = goal == For::Row && rules::is_connected(tracker);
        let mut rows = Vec::new();
        if flag(tracker, "requiresBaseUrl") == Some(true) {
            let key = goal.key("url", &id);
            let saved = match goal {
                For::Row => word(tracker, "baseUrl").to_owned(),
                For::NewAccount => String::new(),
            };
            let example = text(tracker, "baseUrlPlaceholder").unwrap_or(copy::URL_EXAMPLE);
            let field = TextField::new(saved, example.to_owned());
            let state = self
                .form
                .draft(key.clone(), field, window, cx, |_, _, _| {});
            rows.push(
                SettingsRow::new(key.clone(), copy::SERVER_URL)
                    .description(copy::base_url_of(&name))
                    .control(row_input(key, state, copy::SERVER_URL, is_locked)),
            );
        }
        let credential = &tracker["credential"];
        let label = word(credential, "label").to_owned();
        let key = goal.key("token", &id);
        let field = TextField::secret(if is_connected { copy::SAVED_SECRET } else { "" });
        let sent = tracker.clone();
        let state = self.form.text(
            format!("{key}:{is_connected}"),
            field,
            window,
            cx,
            move |this, token, _, cx| this.connect(&sent, goal, &token, cx),
        );
        let help = text(credential, "helpUrl")
            .filter(|url| goal == For::Row && url.starts_with("https://"))
            .map(|url| link(format!("help-{id}"), copy::CREATE_ONE, url.to_owned()));
        let mut gone = json!({ "tracker": tracker["tracker"], "token": null });
        if let Some(account) = text(tracker, "accountId") {
            gone["accountId"] = json!(account);
        }
        let disconnect = is_connected.then(|| {
            IconButton::new(format!("disconnect-{id}"), IconName::Close)
                .label(copy::disconnect(&name))
                .variant(ButtonVariant::GhostDestructive)
                .size(ButtonSize::IconSm)
                .disabled(is_locked)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.change_tracker(id.clone(), "issueTrackers.connect", gone.clone(), cx);
                }))
        });
        rows.push(
            SettingsRow::new(key.clone(), label.clone())
                .description(match goal {
                    For::Row => copy::STORED_ON_SERVER.to_owned(),
                    For::NewAccount => copy::new_account(&name),
                })
                .control(
                    controls()
                        .children(help)
                        .child(row_input(key, state, label, is_locked))
                        .children(disconnect),
                ),
        );
        rows
    }

    /// One picker for each project: which of the tracker's scopes it reads, if any.
    fn project_rows(
        &self,
        tracker: &Value,
        bindings: &Map<String, Value>,
        is_locked: bool,
        cx: &mut Context<Self>,
    ) -> Vec<SettingsRow> {
        let has_scopes = !list(tracker, "scopes").is_empty()
            || bindings
                .values()
                .any(|binding| !rules::bound(tracker, Some(binding)).is_empty());
        if self.projects.is_empty() || !has_scopes {
            return Vec::new();
        }
        let id = rules::tracker_id(tracker);
        let (name, scope) = (word(tracker, "displayName"), word(tracker, "scopeNoun"));
        let is_locked = is_locked || self.trackers.is_pending;
        let mut rows = vec![
            SettingsRow::new(format!("projects-{id}"), copy::PROJECTS)
                .description(copy::pick_scopes(name, scope)),
        ];
        for (project, title) in &self.projects {
            let bound = rules::bound(tracker, bindings.get(project));
            let label = if bound.is_empty() {
                copy::NOT_BOUND.to_owned()
            } else {
                rules::scope_names(tracker, &bound)
            };
            let screen = cx.weak_entity();
            let (key, project, tracker) = (id.clone(), project.clone(), tracker.clone());
            let picker = Choice::new(format!("bind-{id}-{project}"), "")
                .options(rules::scope_options(&tracker, &bound))
                .several(label, bound.clone())
                .disabled(is_locked)
                .aria_label(format!("{name} {scope} for {title}"))
                .on_pick(move |picked, _, cx| {
                    let input = rules::bind_input(&project, &tracker, &bound, picked);
                    let _ = screen.update(cx, |this, cx| {
                        this.change_tracker(key.clone(), "issueTrackers.bindProject", input, cx);
                    });
                });
            rows.push(
                SettingsRow::new(format!("project-{id}-{title}"), title.clone()).control(picker),
            );
        }
        rows
    }
}
