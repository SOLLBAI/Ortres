//! Reads or edits one rule file (`RuleFileDialog.tsx`).

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::strings as s;
use crate::screens::agents::fields::controls::Block;
use crate::screens::agents::kit;
use crate::screens::agents::strings::with;
use crate::screens::agents::workspace::Workspace;
use crate::screens::agents::workspace::document::text;
use crate::screens::agents::workspace::rules::{FILE_MAX, FILES, cut, patch, too_long_to_send};
use crate::ui::markdown::{MarkdownOptions, markdown_view};
use crate::ui::{
    Button, ButtonSize, ButtonVariant, Dialog, DialogPanel, SegmentedTab, SegmentedTabs,
    TextareaField,
};

pub struct Closed;

pub struct RuleFile {
    workspace: Entity<Workspace>,
    team: String,
    file: Value,
    content: Block,
    preview: bool,
    back: Option<FocusHandle>,
    focus: FocusHandle,
}

impl EventEmitter<Closed> for RuleFile {}

impl RuleFile {
    pub fn new(
        workspace: Entity<Workspace>,
        team: String,
        file: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let content = Block::new(
            text(&file, "content"),
            "",
            window,
            cx,
            |this: &mut Self, typed, window, cx| {
                this.content.follow(&cut(&typed, FILE_MAX), window, cx);
                cx.notify();
            },
        );
        let can_edit = workspace.read(cx).can_edit();
        let focus = cx.focus_handle();
        let back = window.focused(cx);
        window.focus(&focus, cx);
        Self {
            workspace,
            team,
            file,
            content,
            preview: !can_edit,
            back,
            focus,
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let content = self.content.state.read(cx).value().to_string();
        let mut change = json!({ "content": content });
        if too_long_to_send(&content) {
            change["sending"] = json!("when-needed");
        }
        let (team, id) = (self.team.clone(), text(&self.file, "id").to_owned());
        self.workspace.update(cx, |workspace, cx| {
            workspace.edit(move |doc| patch(doc, &team, FILES, &id, &change), cx);
        });
        self.close(window, cx);
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(back) = self.back.take() {
            window.focus(&back, cx);
        }
        cx.emit(Closed);
    }
}

impl Render for RuleFile {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let can_edit = self.workspace.read(cx).can_edit();
        let name = text(&self.file, "name").to_owned();
        let content = self.content.state.read(cx).value().to_string();
        let unchanged = content.trim().is_empty() || content == text(&self.file, "content");
        let hint = if text(&self.file, "sending") == "always" {
            s::SENT_IN_FULL
        } else {
            s::SEEN_BY_NAME
        };
        let view = cx.weak_entity();
        let tabs = SegmentedTabs::new(
            "rule-file-tabs",
            vec![
                SegmentedTab::new("edit", s::EDIT),
                SegmentedTab::new("preview", s::PREVIEW),
            ],
            if self.preview { "preview" } else { "edit" },
        )
        .fit(true)
        .on_change(move |tab, _, cx| {
            let preview = tab == "preview";
            let _ = view.update(cx, |this, cx| {
                this.preview = preview;
                cx.notify();
            });
        });
        let body = if self.preview {
            div()
                .min_h(px(256.))
                .text_sm()
                .child(markdown_view(
                    "rule-file-preview",
                    content,
                    MarkdownOptions::default(),
                ))
                .into_any_element()
        } else {
            TextareaField::new("rule-file-content", self.content.state.clone())
                .height(px(264.))
                .aria_label(with(s::CONTENT_OF, "name", &name))
                .into_any_element()
        };
        let (this, escape) = (cx.weak_entity(), cx.weak_entity());
        let mut panel = DialogPanel::new("rule-file-panel");
        if can_edit {
            panel = panel.child(tabs);
        }
        let dialog = Dialog::new("rule-file")
            .open(true)
            .max_width(px(672.))
            .title(name)
            .description(hint)
            .child(panel.child(body))
            .footer(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("rule-file-cancel")
                            .label(if can_edit { s::CANCEL } else { s::CLOSE })
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
                    )
                    .when(can_edit, |this| {
                        this.child(
                            Button::new("rule-file-save")
                                .label(s::SAVE)
                                .size(ButtonSize::Sm)
                                .disabled(unchanged)
                                .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                        )
                    }),
            )
            .on_open_change(move |_, window, cx| {
                let _ = this.update(cx, |this, cx| this.close(window, cx));
            });
        kit::modal(dialog, &self.focus, window, move |window, cx| {
            let _ = escape.update(cx, |this, cx| this.close(window, cx));
        })
    }
}
