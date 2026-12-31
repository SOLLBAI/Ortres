//! The profile list of `BrowserProfilesSetting`: add, rename, clear and remove. Cookie import
//! is not part of the native app.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use crate::live::commands::new_id;
use crate::live::{self, Live};
use crate::screens::settings::connected::{Notice, TextField, ready_config};
use crate::ui::dialog::AlertDialog;
use crate::ui::{
    Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, InputField, InputSize, SettingsRow,
};

use super::view::BrowserScreen;
use super::{BrowserProfile, DEFAULT_PROFILE_ID, INCOGNITO_PROFILE_ID, copy};

/// `BROWSER_PROFILE_MAX_COUNT` and `BROWSER_PROFILE_NAME_MAX_LENGTH`.
const MAX_COUNT: usize = 24;
const NAME_MAX_LENGTH: usize = 48;

/// The dialog that asks before data is deleted.
pub(super) struct Question {
    /// Removing the profile too, not only its data.
    remove: bool,
    id: String,
    name: String,
    busy: bool,
    failed: bool,
}

/// The stored list: the person's own profiles, without the built-in ones.
fn stored(profiles: &[BrowserProfile]) -> Vec<Value> {
    profiles
        .iter()
        .filter(|profile| !is_built_in(&profile.id))
        .map(|profile| json!({ "id": profile.id, "name": profile.name, "kind": "persistent" }))
        .collect()
}

fn is_built_in(id: &str) -> bool {
    id == DEFAULT_PROFILE_ID || id == INCOGNITO_PROFILE_ID
}

/// `createProfile`'s name: the first of "New profile", "New profile 2", … not taken.
fn new_name(profiles: &[BrowserProfile]) -> String {
    let taken = |name: &str| profiles.iter().any(|profile| profile.name == name);
    let mut name = copy::NEW_PROFILE.to_owned();
    let mut index = 2;
    while taken(&name) {
        name = format!("{} {index}", copy::NEW_PROFILE);
        index += 1;
    }
    name
}

/// Whether a server browser is there to delete a profile's data.
fn can_clear(cx: &App) -> bool {
    ready_config(cx)
        .is_some_and(|config| config["environment"]["capabilities"]["serverBrowser"] == true)
}

impl BrowserScreen {
    fn save_profiles(&mut self, profiles: Vec<Value>, cx: &mut Context<Self>) {
        self.patch(&[("browserProfiles", json!(profiles))], cx);
    }

    fn add_profile(&mut self, cx: &mut Context<Self>) {
        let own = &self.model().profiles;
        let mut profiles = stored(own);
        if profiles.len() >= MAX_COUNT {
            return;
        }
        profiles.push(
            json!({ "id": format!("profile-{}", new_id()), "name": new_name(own),
            "kind": "persistent" }),
        );
        self.save_profiles(profiles, cx);
    }

    fn rename_profile(&mut self, id: &str, name: &str, cx: &mut Context<Self>) {
        let name: String = name.trim().chars().take(NAME_MAX_LENGTH).collect();
        if name.is_empty() {
            // The field goes back to the stored name.
            self.form.forget(&format!("profile-name-{id}"));
            cx.notify();
            return;
        }
        let mut profiles = stored(&self.model().profiles);
        for profile in profiles.iter_mut().filter(|profile| profile["id"] == id) {
            profile["name"] = json!(name);
        }
        self.save_profiles(profiles, cx);
    }

    fn drop_profile(&mut self, id: &str, cx: &mut Context<Self>) {
        let mut profiles = stored(&self.model().profiles);
        profiles.retain(|profile| profile["id"] != id);
        if self.model().default_profile_id == id {
            self.patch(
                &[("browserDefaultProfileId", json!(DEFAULT_PROFILE_ID))],
                cx,
            );
        }
        self.form.forget(&format!("profile-name-{id}"));
        self.save_profiles(profiles, cx);
    }

    fn ask(&mut self, remove: bool, profile: &BrowserProfile, cx: &mut Context<Self>) {
        self.question = Some(Question {
            remove,
            id: profile.id.clone(),
            name: profile.name.clone(),
            busy: false,
            failed: false,
        });
        cx.notify();
    }

    /// `preview.clearProfile`, and for a removal the profile after its data.
    fn answer(&mut self, cx: &mut Context<Self>) {
        if !can_clear(cx) {
            return;
        }
        let Some(question) = &mut self.question else {
            return;
        };
        if question.busy {
            return;
        }
        let (remove, id, name) = (question.remove, question.id.clone(), question.name.clone());
        question.busy = true;
        question.failed = false;
        // Clearing closes its dialog at once and reports afterwards, as on the web.
        if !remove {
            self.question = None;
        }
        live::call(
            cx,
            "preview.clearProfile",
            json!({ "profileId": id }),
            move |this: &mut Self, answer, cx| {
                match (remove, answer) {
                    (true, Ok(_)) => {
                        this.question = None;
                        this.drop_profile(&id, cx);
                    }
                    (true, Err(_)) => {
                        if let Some(question) = &mut this.question {
                            question.busy = false;
                            question.failed = true;
                        }
                    }
                    (false, Ok(_)) => {
                        this.notice = Some(Notice::success(
                            format!("Cleared {name}'s cookies and cache"),
                            "",
                        ));
                    }
                    (false, Err(error)) => {
                        this.notice = Some(Notice::error(
                            format!("Could not clear {name}'s data"),
                            crate::live::commands::reason(&error),
                        ));
                    }
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    pub(super) fn profile_question(&self, cx: &mut Context<Self>) -> Option<AlertDialog> {
        let question = self.question.as_ref()?;
        let available = Live::get(cx).is_some() && can_clear(cx);
        let title = if question.remove {
            format!("Remove “{}”?", question.name)
        } else {
            format!("Clear “{}”’s cookies and cache?", question.name)
        };
        let mut description = if question.remove {
            copy::REMOVE_DESCRIPTION
        } else {
            copy::CLEAR_DESCRIPTION
        }
        .to_owned();
        if question.failed {
            description = format!("{description} {}", copy::DELETE_FAILED);
        }
        if !available {
            description = format!("{description} {}", copy::CONNECT_TO_REMOVE);
        }
        let confirm_label = match (question.remove, question.busy) {
            (true, true) => copy::REMOVING,
            (true, false) => copy::REMOVE_PROFILE,
            (false, _) => copy::CLEAR_DATA,
        };
        let close = cx.listener(|this, open: &bool, _: &mut Window, cx| {
            if !*open
                && this
                    .question
                    .as_ref()
                    .is_some_and(|question| !question.busy)
            {
                this.question = None;
                cx.notify();
            }
        });
        Some(
            AlertDialog::new("browser-profile-question")
                .open(true)
                .title(title)
                .description(description)
                .cancel_label(copy::CANCEL)
                .confirm_label(confirm_label)
                .destructive(true)
                .pending(question.busy || !available)
                .on_open_change(move |open, window, cx| close(&open, window, cx))
                .on_confirm(cx.listener(|this, _: &ClickEvent, _, cx| this.answer(cx))),
        )
    }

    pub(super) fn profiles_row(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        let disabled = self.blocked("browserDefaultProfileId");
        let available = can_clear(cx);
        let colors = &self.theme().colors;
        let (border, radius) = (colors.border, self.theme().sizes.radius_lg);
        let default_id = self.model().default_profile_id.clone();
        let mut profiles = self.model().profiles.clone();
        profiles.retain(|profile| profile.id != INCOGNITO_PROFILE_ID);
        let full = stored(&profiles).len() >= MAX_COUNT;
        let mut list = div()
            .mt_2()
            .mb_2()
            .rounded(radius)
            .border_1()
            .border_color(border)
            .flex()
            .flex_col();
        for (index, profile) in profiles.iter().enumerate() {
            let is_default = profile.id == default_id;
            let built_in = is_built_in(&profile.id);
            let button = |suffix: &str, label: &'static str| {
                Button::new(SharedString::from(format!(
                    "browser-{suffix}-{}",
                    profile.id
                )))
                .label(label)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Xs)
                .disabled(disabled)
            };
            let name = if built_in {
                div()
                    .text_sm()
                    .child(profile.name.clone())
                    .into_any_element()
            } else {
                let key = format!("profile-name-{}", profile.id);
                let id = profile.id.clone();
                let state = self.form.text(
                    key.clone(),
                    TextField::new(profile.name.clone(), ""),
                    window,
                    cx,
                    move |this: &mut Self, name, _, cx| this.rename_profile(&id, &name, cx),
                );
                div()
                    .w(rems(14.))
                    .child(
                        InputField::new(key, state)
                            .size(InputSize::Sm)
                            .disabled(disabled)
                            .aria_label(format!("Rename {}", profile.name)),
                    )
                    .into_any_element()
            };
            let id = profile.id.clone();
            let set_default = button("default", copy::SET_AS_DEFAULT).on_click(cx.listener(
                move |this, _: &ClickEvent, _: &mut Window, cx| {
                    this.patch(&[("browserDefaultProfileId", json!(id))], cx);
                },
            ));
            let asked = profile.clone();
            let clear = button("clear", copy::CLEAR_PROFILE)
                .disabled(disabled || !available)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.ask(false, &asked, cx);
                }));
            let asked = profile.clone();
            let remove = button("remove", copy::REMOVE_WITH_DATA)
                .disabled(disabled || !available)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.ask(true, &asked, cx);
                }));
            list = list.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .when(index > 0, |row| row.border_t_1().border_color(border))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(name)
                            .when(is_default, |name| {
                                name.child(
                                    Badge::new("browser-default-badge", copy::DEFAULT)
                                        .variant(BadgeVariant::Secondary),
                                )
                            }),
                    )
                    .when(!is_default, |row| row.child(set_default))
                    .child(clear)
                    .when(!built_in, |row| row.child(remove)),
            );
        }
        let add = Button::new("browser-add-profile")
            .label(copy::ADD_PROFILE)
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Sm)
            .disabled(disabled || full)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.add_profile(cx)));
        let row = SettingsRow::new("browser-profiles-row", copy::BROWSER_PROFILES)
            .description(copy::PROFILES_DESCRIPTION)
            .control(add)
            .child(list);
        if full {
            row.status(copy::PROFILE_LIMIT)
        } else {
            row
        }
    }
}
