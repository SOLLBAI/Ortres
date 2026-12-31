//! How commits, pull requests and review guides are written: `SourceControlWritingSettings.tsx`.

use gpui_kit::*;
use serde_json::{Value, json};

use super::{SourceControlScreen, copy, rules, small};
use crate::screens::settings::connected::{TextField, flag, reset_button, text};
use crate::screens::settings::fields::{self, Place, Setting, Stored};
use crate::screens::settings::model_choice::{ModelChoice, offered};
use crate::theme::Theme;
use crate::ui::{Choice, SettingsRow, SettingsSection, Switch, TextareaField};

const STYLE: &str = "sourceControlWritingStyle";
const WRITER: &str = "sourceControlWriterModelSelection";
const GUIDE: &str = "reviewGuideModelSelection";

fn save_style(change: Value, cx: &mut Context<SourceControlScreen>) {
    fields::save_patch::<SourceControlScreen>(json!({ STYLE: change }), STYLE, cx);
}

fn save_model(key: &'static str, selection: Value, cx: &mut Context<SourceControlScreen>) {
    fields::save_patch::<SourceControlScreen>(json!({ key: selection }), key, cx);
}

/// A model of its own for one kind of writing, or none.
struct OwnModel {
    key: &'static str,
    title: &'static str,
    about: &'static str,
    switch: &'static str,
    writes_text: bool,
    commit: fn(&mut SourceControlScreen, Value, &mut Context<SourceControlScreen>),
}

impl SourceControlScreen {
    pub(super) fn writing_section(
        &mut self,
        stored: &Stored,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let config = stored.config.as_deref().cloned().unwrap_or_default();
        let settings = &config["settings"];
        let guides = Setting {
            key: "reviewGuidesEnabled",
            title: copy::REVIEW_GUIDES,
            description: copy::REVIEW_GUIDES_ABOUT.into(),
            place: Place::Server,
            default: json!(false),
            reset: None,
        };
        let mut section = SettingsSection::new(
            "source-control-text-generation",
            copy::COMMITS_AND_PULL_REQUESTS,
        )
        .child(self.style_row(&settings[STYLE], stored, window, cx))
        .child(fields::switch(&guides, stored, cx));
        if stored.value(&guides) == true {
            let model = OwnModel {
                key: GUIDE,
                title: copy::GUIDE_MODEL,
                about: copy::GUIDE_MODEL_ABOUT,
                switch: copy::SEPARATE_GUIDE_MODEL,
                writes_text: false,
                commit: |_, selection, cx| save_model(GUIDE, selection, cx),
            };
            let in_use = [&settings[WRITER], &settings["textGenerationModelSelection"]];
            let instructions = Setting {
                key: "reviewGuideInstructions",
                title: copy::GUIDE_INSTRUCTIONS,
                description: copy::GUIDE_INSTRUCTIONS_ABOUT.into(),
                place: Place::Server,
                default: json!(""),
                reset: Some(copy::RESET_GUIDE_INSTRUCTIONS),
            };
            section = section
                .child(self.model_row(&model, &config, &in_use, stored, window, cx))
                .child(fields::area(
                    self,
                    &instructions,
                    copy::GUIDE_INSTRUCTIONS_EXAMPLE,
                    stored,
                    window,
                    cx,
                ));
        }
        let rows = if self.is_advanced_open {
            let model = OwnModel {
                key: WRITER,
                title: copy::WRITER_MODEL,
                about: copy::WRITER_MODEL_ABOUT,
                switch: copy::SEPARATE_WRITER_MODEL,
                writes_text: true,
                commit: |_, selection, cx| save_model(WRITER, selection, cx),
            };
            let in_use = [&settings["textGenerationModelSelection"]];
            vec![
                template_row(&settings[STYLE], stored, cx).into_any_element(),
                self.model_row(&model, &config, &in_use, stored, window, cx)
                    .into_any_element(),
            ]
        } else {
            Vec::new()
        };
        section.child(fields::advanced(
            "writing-advanced",
            rows,
            self.is_advanced_open,
            cx,
            |this| this.is_advanced_open = !this.is_advanced_open,
        ))
    }

    fn style_row(
        &mut self,
        style: &Value,
        stored: &Stored,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let mode = text(style, "mode").unwrap_or(copy::MODES[0].0);
        let instructions = text(style, "customInstructions").unwrap_or_default();
        let is_locked = stored.is_locked(Place::Server);
        let about = copy::MODES
            .iter()
            .find(|(value, ..)| *value == mode)
            .map_or("", |(.., about)| *about);
        let screen = cx.weak_entity();
        let choice = Choice::new("writing-style", mode.to_owned())
            .options(copy::MODES.map(|(value, label, _)| (value, label)))
            .disabled(is_locked)
            .aria_label(copy::WRITING)
            .on_pick(move |value, _, cx| {
                let change = json!({ "mode": value.as_ref() });
                let _ = screen.update(cx, |_, cx| save_style(change, cx));
            });
        let mut row = SettingsRow::new("source-control-writing-style", copy::WRITING)
            .description(about)
            .control(choice);
        if !is_locked && (mode != copy::MODES[0].0 || !instructions.is_empty()) {
            row = row.reset_action(reset_button(
                "reset-writing",
                copy::RESET_WRITING,
                cx.listener(|_, _: &ClickEvent, _, cx| {
                    let change = json!({ "mode": copy::MODES[0].0, "customInstructions": "" });
                    save_style(change, cx);
                }),
            ));
        }
        let area = (mode == "custom").then(|| {
            let field = TextField::new(instructions.to_owned(), copy::CUSTOM_EXAMPLE);
            let state = self.form.area(STYLE, field, window, cx, |_, value, cx| {
                save_style(json!({ "customInstructions": value.trim() }), cx);
            });
            div().max_w(px(672.)).px_4().pb_4().child(
                TextareaField::new(STYLE, state)
                    .height(px(96.))
                    .disabled(is_locked)
                    .aria_label(copy::CUSTOM_LABEL),
            )
        });
        div().child(row).children(area)
    }

    fn model_row(
        &mut self,
        model: &OwnModel,
        config: &Value,
        in_use: &[&Value],
        stored: &Stored,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        let selection = Some(config["settings"][model.key].clone()).filter(|it| !it.is_null());
        let is_on = selection.is_some();
        let is_locked = stored.is_locked(Place::Server);
        let seed = rules::seed(config, in_use, model.writes_text);
        let is_nothing_offered = is_on && offered(config, None, model.writes_text).is_empty();
        let can_switch = is_on || seed.is_some();
        let (screen, commit) = (cx.weak_entity(), model.commit);
        let toggle = Switch::new(format!("own-{}", model.key))
            .checked(is_on)
            .disabled(is_locked || !can_switch)
            .aria_label(model.switch)
            .on_change(move |checked, _, cx| {
                let selection = if *checked { seed.clone() } else { None };
                let _ = screen.update(cx, |this, cx| {
                    commit(this, selection.unwrap_or_default(), cx);
                });
            });
        let mut control = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap_2();
        if is_nothing_offered && model.writes_text {
            let theme = Theme::installed(cx).clone();
            control = control.child(small(&theme).child(copy::NO_WRITERS));
        } else if is_on {
            let picker = ModelChoice {
                key: model.key,
                label: model.title,
                config,
                selection,
                none: None,
                writes_text: model.writes_text,
                is_locked,
                commit,
            };
            control = control.child(picker.draw(self, window, cx));
        }
        SettingsRow::new(model.key, model.title)
            .description(model.about)
            .control(control.child(toggle))
    }
}

fn template_row(
    style: &Value,
    stored: &Stored,
    cx: &mut Context<SourceControlScreen>,
) -> SettingsRow {
    let follows = flag(style, "followChangeRequestTemplates") != Some(false);
    let is_locked = stored.is_locked(Place::Server);
    let save = |follows: bool, cx: &mut Context<SourceControlScreen>| {
        save_style(json!({ "followChangeRequestTemplates": follows }), cx);
    };
    let screen = cx.weak_entity();
    let row = SettingsRow::new("follow-change-request-templates", copy::TEMPLATES)
        .description(copy::TEMPLATES_ABOUT)
        .control(
            Switch::new("follow-templates")
                .checked(follows)
                .disabled(is_locked)
                .aria_label(copy::TEMPLATES)
                .on_change(move |checked, _, cx| {
                    let _ = screen.update(cx, |_, cx| save(*checked, cx));
                }),
        );
    if follows || is_locked {
        return row;
    }
    row.reset_action(reset_button(
        "reset-templates",
        copy::RESET_TEMPLATES,
        cx.listener(move |_, _: &ClickEvent, _, cx| save(true, cx)),
    ))
}
