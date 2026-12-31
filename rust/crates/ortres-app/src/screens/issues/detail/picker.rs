//! Which labels are on and who is assigned. What is picked is written when the list closes.

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::Sizable;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::popover::Popover;
use gpui_kit::*;
use ortres_client::pull_request_selection::{SelectionDraft, toggle_selection};
use serde_json::json;

use super::IssueScreen;
use super::model::Detail;
use super::strings as copy;
use crate::live;
use crate::screens::pull_requests::detail::model::readable_failure;
use crate::screens::pull_requests::detail::parts::{hinted, icon};
use crate::screens::pull_requests::pickers::{Candidate, candidate_rows};
use crate::ui::input::input_state;
use crate::ui::{InputField, InputSize, Spinner};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerKind {
    Labels,
    Assignees,
}

#[derive(Default)]
pub struct Picker {
    open: bool,
    input: Option<(Entity<InputState>, Subscription)>,
    pub draft: SelectionDraft<Candidate>,
    sending: bool,
}

struct Look {
    id: &'static str,
    glyph: AssetIcon,
    label: &'static str,
    search: &'static str,
    empty: &'static str,
    no_match: &'static str,
    unreadable: &'static str,
    truncated: &'static str,
    mark: &'static str,
    refused: &'static str,
}

const LABELS: Look = Look {
    id: "issue-labels",
    glyph: AssetIcon::Tag,
    label: copy::CHANGE_LABELS,
    search: copy::SEARCH_LABELS,
    empty: copy::NO_LABELS,
    no_match: copy::NO_LABEL_MATCH,
    unreadable: copy::LABELS_UNREADABLE,
    truncated: copy::LABELS_TRUNCATED,
    mark: copy::APPLIED,
    refused: copy::COULD_NOT_CHANGE_LABELS,
};

const ASSIGNEES: Look = Look {
    id: "issue-assignees",
    glyph: AssetIcon::UserPlus,
    label: copy::CHANGE_ASSIGNEES,
    search: copy::SEARCH_PEOPLE,
    empty: copy::NOBODY_ASSIGNABLE,
    no_match: copy::NOBODY_MATCHES,
    unreadable: copy::PEOPLE_UNREADABLE,
    truncated: copy::PEOPLE_TRUNCATED,
    mark: copy::ASSIGNED,
    refused: copy::COULD_NOT_CHANGE_ASSIGNEES,
};

impl PickerKind {
    fn look(self) -> &'static Look {
        match self {
            Self::Labels => &LABELS,
            Self::Assignees => &ASSIGNEES,
        }
    }
}

impl IssueScreen {
    fn picker_state(&mut self, kind: PickerKind) -> &mut Picker {
        let [labels, assignees] = &mut self.pickers;
        match kind {
            PickerKind::Labels => labels,
            PickerKind::Assignees => assignees,
        }
    }

    /// The button that opens the list, or why it cannot be opened.
    pub(super) fn picker(
        &self,
        kind: PickerKind,
        refused: Option<&'static str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let look = kind.look();
        if let Some(reason) = refused {
            let quiet = self.theme.colors.muted_foreground.opacity(0.6);
            let glyph = div().px_1().child(icon(look.glyph, 14., quiet));
            return hinted(look.id, reason, glyph).into_any_element();
        }
        let state = &self.pickers[kind as usize];
        let screen = cx.entity().downgrade();
        let content = screen.clone();
        let trigger = KitButton::new(look.id)
            .ghost()
            .xsmall()
            .icon(look.glyph)
            .loading(state.sending)
            .tooltip(look.label)
            .accessibility_label(look.label);
        Popover::new(SharedString::from(format!("{}-list", look.id)))
            .trigger(trigger)
            .open(state.open)
            .on_open_change(move |open, window, cx| {
                let open = *open;
                let _ = screen.update(cx, |this, cx| {
                    if open {
                        this.open_picker(kind, window, cx);
                    } else {
                        this.close_picker(kind, cx);
                    }
                });
            })
            .content(move |_, _, cx| {
                content
                    .update(cx, |this, cx| this.candidate_list(kind, cx))
                    .unwrap_or_else(|_| Empty.into_any_element())
            })
            .into_any_element()
    }

    fn open_picker(&mut self, kind: PickerKind, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reference) = &self.reference else {
            return;
        };
        let payload = reference.with(json!({}));
        if self.pickers[kind as usize].sending {
            return;
        }
        let input = input_state(window, cx, kind.look().search);
        let typing = cx.subscribe(&input, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let field = input.clone();
        // After the popover took the focus for itself.
        window.defer(cx, move |window, cx| {
            field.update(cx, |field, cx| field.focus(window, cx));
        });
        *self.picker_state(kind) = Picker {
            open: true,
            input: Some((input, typing)),
            ..Picker::default()
        };
        let turn = self.candidates.start();
        live::call(cx, "issues.candidates", payload, move |this, result, cx| {
            this.candidates.finish(turn, result);
            cx.notify();
        });
        cx.notify();
    }

    fn candidate_list(&mut self, kind: PickerKind, cx: &mut Context<Self>) -> AnyElement {
        let look = kind.look();
        let muted = self.theme.colors.muted_foreground;
        let quiet = |text: String| {
            div()
                .px_2()
                .py_2()
                .text_xs()
                .text_color(muted)
                .child(text)
                .into_any_element()
        };
        let state = &self.pickers[kind as usize];
        let query = state
            .input
            .as_ref()
            .map(|(input, _)| input.read(cx).value().trim().to_lowercase())
            .unwrap_or_default();
        let mut truncated = false;
        let body = match (&self.candidates.value, &self.detail.value) {
            (Some(answer), Some(detail)) => {
                truncated = answer["truncated"] == true;
                let mut rows = match kind {
                    PickerKind::Labels => detail.label_candidates(answer),
                    PickerKind::Assignees => detail.people_candidates(answer),
                };
                rows.retain(|it| {
                    let has = |text: &str| text.to_lowercase().contains(&query);
                    has(&it.name) || it.hint.as_deref().is_some_and(has)
                });
                if rows.is_empty() {
                    let text = if query.is_empty() {
                        look.empty
                    } else {
                        look.no_match
                    };
                    quiet(text.to_owned())
                } else {
                    let screen = cx.entity().downgrade();
                    let toggle = move |item: &Candidate, cx: &mut App| {
                        let _ = screen.update(cx, |this, cx| {
                            let state = this.picker_state(kind);
                            state.draft = toggle_selection(
                                &state.draft,
                                &item.key,
                                item.clone(),
                                item.selected,
                            );
                            cx.notify();
                        });
                    };
                    let people = kind == PickerKind::Assignees;
                    candidate_rows(&self.theme, rows, &state.draft, people, look.mark, toggle)
                }
            }
            _ => match &self.candidates.error {
                Some(error) if !self.candidates.pending => {
                    let reason = readable_failure(error, "");
                    quiet(
                        format!("{} {reason}", look.unreadable)
                            .trim_end()
                            .to_owned(),
                    )
                }
                _ => div()
                    .p_2()
                    .child(Spinner::new("issue-candidates-loading").label(copy::LOADING))
                    .into_any_element(),
            },
        };
        div()
            .w(px(300.))
            .flex()
            .flex_col()
            .gap_2()
            .children(state.input.as_ref().map(|(input, _)| {
                InputField::new(format!("{}-search", look.id), input.clone())
                    .size(InputSize::Sm)
                    .aria_label(look.search)
            }))
            .child(body)
            .children(truncated.then(|| quiet(look.truncated.to_owned())))
            .into_any_element()
    }

    pub(super) fn close_picker(&mut self, kind: PickerKind, cx: &mut Context<Self>) {
        let state = self.picker_state(kind);
        state.open = false;
        state.input = None;
        let draft = std::mem::take(&mut state.draft);
        cx.notify();
        let Some(detail) = self.detail.value.clone() else {
            return;
        };
        let Some(patch) = patch(kind, &detail, &draft) else {
            return;
        };
        self.picker_state(kind).sending = true;
        let refused = kind.look().refused;
        self.write("issues.update", patch, refused, cx, move |this, _, _| {
            this.picker_state(kind).sending = false;
        });
    }
}

/// The write that carries out what was picked.
fn patch(
    kind: PickerKind,
    detail: &Detail,
    draft: &SelectionDraft<Candidate>,
) -> Option<serde_json::Value> {
    Some(match kind {
        PickerKind::Labels => json!({ "labels": detail.labels_after(draft)? }),
        PickerKind::Assignees => json!({ "assignees": detail.assignees_after(draft)? }),
    })
}
