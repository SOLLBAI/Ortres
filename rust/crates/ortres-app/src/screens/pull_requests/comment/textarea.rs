//! A Markdown text area that completes `@login`, `#123` and GitLab's `!123`.

use std::time::Duration;

use gpui_kit::component::input::{
    Enter, Escape, IndentInline, InputEvent, MoveDown, MoveUp, TextareaState,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use serde_json::{Value, json};

use super::completion::{Candidate, Completes, Trigger, candidates, detect, insert};
use super::format::Mark;
use super::strings as copy;
use crate::live;
use crate::theme::Theme;
use crate::ui::input::TextareaField;

const SEARCH_DELAY: Duration = Duration::from_millis(200);

/// What a text area starts from.
#[derive(Default)]
pub struct TextStart {
    pub label: SharedString,
    pub placeholder: SharedString,
    pub value: String,
    pub completes: Option<Completes>,
}

/// What the text area tells the form around it.
pub enum TextareaChange {
    Edited,
    /// Ctrl+Enter.
    Submit,
}

pub struct MarkdownTextarea {
    theme: Theme,
    id: SharedString,
    label: SharedString,
    state: Entity<TextareaState>,
    completes: Option<Completes>,
    trigger: Option<Trigger>,
    /// Where a trigger was closed with Escape.
    dismissed_at: Option<usize>,
    options: Option<(char, Value)>,
    failed: bool,
    pending: bool,
    active: usize,
    height: Pixels,
    disabled: bool,
    search: Option<Task<()>>,
    _changes: Subscription,
}

impl EventEmitter<TextareaChange> for MarkdownTextarea {}

impl MarkdownTextarea {
    pub fn new(
        theme: Theme,
        id: impl Into<SharedString>,
        start: TextStart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let TextStart {
            label,
            placeholder,
            value,
            completes,
        } = start;
        let state = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(placeholder)
                .default_value(value)
        });
        let changes = cx.subscribe(&state, |this, _, event, cx| match event {
            InputEvent::Change => {
                this.dismissed_at = None;
                this.follow_caret(cx);
                cx.emit(TextareaChange::Edited);
            }
            InputEvent::PressEnter { secondary, .. } if *secondary => {
                cx.emit(TextareaChange::Submit);
            }
            InputEvent::Blur => {
                this.trigger = None;
                cx.notify();
            }
            _ => {}
        });
        Self {
            theme,
            id: id.into(),
            label,
            state,
            completes,
            trigger: None,
            dismissed_at: None,
            options: None,
            failed: false,
            pending: false,
            active: 0,
            height: px(120.),
            disabled: false,
            search: None,
            _changes: changes,
        }
    }

    pub fn value(&self, cx: &App) -> String {
        self.state.read(cx).value().to_string()
    }

    pub fn set_value(&mut self, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        let value = value.to_owned();
        self.trigger = None;
        self.state
            .update(cx, |state, cx| state.set_value(value, window, cx));
        cx.notify();
    }

    pub fn set_placeholder(
        &mut self,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state.update(cx, |state, cx| {
            state.set_placeholder(placeholder, window, cx);
        });
    }

    pub fn set_disabled(&mut self, disabled: bool, cx: &mut Context<Self>) {
        if self.disabled != disabled {
            self.disabled = disabled;
            cx.notify();
        }
    }

    #[cfg(test)]
    pub fn is_disabled(&self) -> bool {
        self.disabled
    }

    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| state.focus(window, cx));
    }

    /// Formats what is selected, or writes the marks at the caret.
    pub fn mark(&mut self, mark: Mark, window: &mut Window, cx: &mut Context<Self>) {
        if self.disabled {
            return;
        }
        let edit = {
            let state = self.state.read(cx);
            mark.apply(&state.value(), state.selected_range())
        };
        self.state.update(cx, |state, cx| {
            state.set_selected_range(edit.range, cx);
            state.replace(edit.text, window, cx);
            state.set_selected_range(edit.selection, cx);
            state.focus(window, cx);
        });
        self.follow_caret(cx);
        cx.emit(TextareaChange::Edited);
    }

    /// As tall as its lines, from four to twelve of them; says whether that changed.
    pub fn fit_lines(&mut self, cx: &mut Context<Self>) -> bool {
        let lines = self.value(cx).split('\n').count().clamp(4, 12);
        let height = px(20. * lines as f32 + 16.);
        let changed = self.height != height;
        if changed {
            self.height = height;
            cx.notify();
        }
        changed
    }

    /// Escape and the arrows belong to the list of suggestions while it is open.
    pub fn is_completing(&self) -> bool {
        self.trigger
            .as_ref()
            .is_some_and(|trigger| self.dismissed_at != Some(trigger.range.start))
    }

    fn follow_caret(&mut self, cx: &mut Context<Self>) {
        let Some(completes) = &self.completes else {
            return;
        };
        let state = self.state.read(cx);
        let next = detect(&state.value(), state.cursor(), completes);
        let same = |a: &Option<Trigger>, b: &Option<Trigger>| {
            a.as_ref().map(|it| (it.sigil, &it.query)) == b.as_ref().map(|it| (it.sigil, &it.query))
        };
        let changed = !same(&self.trigger, &next);
        self.trigger = next;
        if changed {
            self.active = 0;
            self.start_search(cx);
        }
        cx.notify();
    }

    /// Asks once for the unsearched list, which narrows here, and for a search once typing rests.
    fn start_search(&mut self, cx: &mut Context<Self>) {
        self.search = None;
        self.pending = false;
        let Some(trigger) = self.trigger.clone() else {
            return;
        };
        if self
            .options
            .as_ref()
            .is_none_or(|(sigil, _)| *sigil != trigger.sigil)
        {
            self.options = None;
            self.ask(trigger.sigil, String::new(), cx);
        }
        if trigger.query.is_empty() {
            return;
        }
        self.pending = true;
        self.search = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                let query = trigger.query.chars().take(100).collect();
                this.ask(trigger.sigil, query, cx);
            });
        }));
    }

    fn ask(&mut self, sigil: char, query: String, cx: &mut Context<Self>) {
        let Some(completes) = &self.completes else {
            return;
        };
        let mut payload = if sigil == '@' {
            json!({ "kind": "authors", "projectId": completes.project_id })
        } else {
            json!({
                "kind": "references",
                "projectId": completes.project_id,
                "sigil": sigil.to_string(),
            })
        };
        if !query.is_empty() {
            payload["query"] = json!(query);
        }
        self.pending = true;
        live::call(
            cx,
            "pullRequests.filterOptions",
            payload,
            move |this, result, cx| {
                // An answer to an earlier search says nothing about what is typed now.
                let current = this.trigger.as_ref().is_some_and(|trigger| {
                    trigger.sigil == sigil
                        && (query.is_empty() || trigger.query.starts_with(&query))
                });
                if !current {
                    return;
                }
                this.pending = false;
                this.failed = result.is_err();
                if let Ok(options) = result {
                    this.options = Some((sigil, options));
                }
                cx.notify();
            },
        );
    }

    fn candidates(&self) -> Vec<Candidate> {
        match (&self.trigger, &self.options) {
            (Some(trigger), Some((sigil, options))) if *sigil == trigger.sigil => {
                candidates(trigger, options)
            }
            _ => Vec::new(),
        }
    }

    fn choose(&mut self, token: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(trigger) = self.trigger.take() else {
            return;
        };
        let (text, caret) = insert(&self.state.read(cx).value(), &trigger, token);
        self.state.update(cx, |state, cx| {
            state.set_value(text, window, cx);
            state.set_selected_range(caret..caret, cx);
        });
        cx.emit(TextareaChange::Edited);
        cx.notify();
    }

    fn step(&mut self, step: isize, cx: &mut Context<Self>) {
        let count = self.candidates().len();
        if !self.is_completing() || count == 0 {
            return;
        }
        self.active = (self.active.min(count - 1))
            .checked_add_signed(step)
            .map_or(count - 1, |next| next % count);
        cx.stop_propagation();
        cx.notify();
    }

    fn choose_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_completing() {
            return;
        }
        let candidates = self.candidates();
        let active = self.active.min(candidates.len().saturating_sub(1));
        if let Some(candidate) = candidates.get(active) {
            self.choose(&candidate.token, window, cx);
            cx.stop_propagation();
        }
    }

    fn suggestions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = &self.theme.colors;
        let candidates = self.candidates();
        let active = self.active.min(candidates.len().saturating_sub(1));
        let mention = self.trigger.as_ref().is_some_and(|it| it.sigil == '@');
        let notice = match (mention, self.pending, self.failed) {
            (true, true, _) => copy::MENTION_PENDING,
            (true, _, true) => copy::MENTION_FAILED,
            (true, ..) => copy::MENTION_NONE,
            (false, true, _) => copy::REFERENCE_PENDING,
            (false, _, true) => copy::REFERENCE_FAILED,
            (false, ..) => copy::REFERENCE_NONE,
        };
        let empty = candidates.is_empty();
        let rows = candidates
            .into_iter()
            .enumerate()
            .map(|(index, candidate)| {
                let token = candidate.token.clone();
                div()
                    .id(SharedString::from(format!("{}-option-{index}", self.id)))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded(self.theme.sizes.radius_md)
                    .cursor_pointer()
                    .when(index == active, |row| {
                        row.bg(colors.accent).text_color(colors.accent_foreground)
                    })
                    // On the press, so the text keeps the focus and the caret.
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.choose(&token, window, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(div().font_weight(FontWeight::MEDIUM).child(candidate.label))
                    .children(candidate.detail.map(|detail| {
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(colors.muted_foreground)
                            .child(detail)
                    }))
            });
        div()
            .id(SharedString::from(format!("{}-suggestions", self.id)))
            .occlude()
            .flex()
            .flex_col()
            .w(px(if mention { 288. } else { 384. }))
            .p_1()
            .text_sm()
            .rounded(self.theme.sizes.radius_lg)
            .border_1()
            .border_color(colors.border)
            .bg(colors.popover)
            .text_color(colors.popover_foreground)
            .shadow_md()
            .children(rows)
            .when(empty, |list| {
                list.child(
                    div()
                        .p_1()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .child(notice),
                )
            })
    }
}

impl Render for MarkdownTextarea {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.theme = Theme::installed(cx).clone();
        let open = self.is_completing();
        div()
            .w_full()
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| this.step(-1, cx)))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| this.step(1, cx)))
            .capture_action(cx.listener(|this, enter: &Enter, window, cx| {
                if !enter.secondary && !enter.shift {
                    this.choose_active(window, cx);
                }
            }))
            .capture_action(
                cx.listener(|this, _: &IndentInline, window, cx| this.choose_active(window, cx)),
            )
            .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                if this.is_completing() {
                    this.dismissed_at = this.trigger.as_ref().map(|it| it.range.start);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(
                TextareaField::new(self.id.clone(), self.state.clone())
                    .height(self.height)
                    .disabled(self.disabled)
                    .aria_label(self.label.clone()),
            )
            .when(open, |area| {
                area.child(deferred(
                    anchored()
                        .snap_to_window_with_margin(px(8.))
                        .child(self.suggestions(cx)),
                ))
            })
    }
}
