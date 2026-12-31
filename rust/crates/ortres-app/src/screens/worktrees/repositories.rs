//! Which tracked repositories a new worktree thread gets a worktree of
//! (`WorktreeRepositoriesControl.tsx`). The choice goes into `ThreadContext::new_thread()`.

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::InputState;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Map, Value, json};

use super::rules::{self, Repository, Selection};
use super::strings;
use crate::live::{self, Live};
use crate::screens::thread::page::ThreadContext;
use crate::theme::Theme;
use crate::ui::input::input_state;
use crate::ui::{Button, ButtonSize, ButtonVariant, InputField, InputSize};

/// The web app keeps both in the browser, outside its settings.
const CHOSEN: &str = "worktreeRepositoriesByProject";
const BASE_BRANCHES: &str = "worktreeBaseBranchByProject";
/// A checklist this long gets a filter.
const FILTER_ABOVE: usize = 8;

fn remembered(key: &str, project_id: &str, cx: &App) -> Option<Value> {
    let live = Live::get(cx)?;
    live.preferences()
        .values()
        .get(key)?
        .get(project_id)
        .cloned()
}

fn remember(key: &str, project_id: &str, value: Value, cx: &mut App) {
    let held = Live::get(cx).and_then(|live| live.preferences().values().get(key).cloned());
    let mut all = match held {
        Some(Value::Object(all)) => all,
        _ => Map::new(),
    };
    all.insert(project_id.to_owned(), value);
    // The choice still counts for this thread when it cannot be kept for the next one.
    let _ = live::save_preferences(cx, &[(key, Value::Object(all))]);
}

/// The branch that the repositories of a plain folder start from; empty for their own defaults.
pub fn base_branch(project_id: &str, cx: &App) -> String {
    let held = remembered(BASE_BRANCHES, project_id, cx);
    let held = held.as_ref().and_then(Value::as_str);
    held.unwrap_or_default().to_owned()
}

pub struct Repositories {
    context: Entity<ThreadContext>,
    project_id: String,
    /// A plain folder has no branch picker of its own, so the base branch is named here.
    names_base: bool,
    /// `None` while they load, or when they cannot be read.
    choices: Option<Vec<Repository>>,
    filter: Option<Entity<InputState>>,
    base: Option<Entity<InputState>>,
    _inputs: Vec<Subscription>,
}

impl Repositories {
    pub fn new(
        context: Entity<ThreadContext>,
        project_id: String,
        project_root: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let request = json!({ "projectId": project_id });
        live::call(
            cx,
            "workspace.listFolders",
            request,
            move |this: &mut Self, answer, cx| {
                if let Ok(answer) = answer {
                    this.take_folders(&answer["folders"], &project_root, cx);
                }
            },
        );
        Self {
            context,
            project_id,
            names_base: false,
            choices: None,
            filter: None,
            base: None,
            _inputs: Vec::new(),
        }
    }

    pub fn take_folders(&mut self, folders: &Value, root: &str, cx: &mut Context<Self>) {
        let choices = rules::repositories(folders, root);
        let held = remembered(CHOSEN, &self.project_id, cx);
        let held = held.and_then(|held| serde_json::from_value::<Vec<String>>(held).ok());
        let chosen = self.context.read(cx).new_thread().repositories.clone();
        // What the project does not track any more cannot be sent.
        if let Some(chosen) = chosen.or(held) {
            let kept = rules::selection(&choices, Some(&chosen)).selected;
            self.set(kept, cx);
        }
        self.choices = Some(choices);
        cx.notify();
    }

    pub fn names_base(&mut self, names_base: bool, cx: &mut Context<Self>) {
        if self.names_base != names_base {
            self.names_base = names_base;
            cx.notify();
        }
    }

    pub fn has_choices(&self) -> bool {
        self.choices
            .as_ref()
            .is_some_and(|choices| !choices.is_empty())
    }

    fn set(&self, paths: Vec<String>, cx: &mut Context<Self>) {
        self.context.update(cx, |context, cx| {
            let mut next = context.new_thread().clone();
            next.repositories = Some(paths);
            context.set_new_thread(next, cx);
        });
    }

    fn choose(&self, paths: Vec<String>, cx: &mut Context<Self>) {
        remember(CHOSEN, &self.project_id, json!(paths), cx);
        self.set(paths, cx);
        cx.notify();
    }

    fn selection(&self, cx: &App) -> Selection {
        let chosen = self.context.read(cx).new_thread().repositories.as_deref();
        rules::selection(self.choices.as_deref().unwrap_or_default(), chosen)
    }

    fn on_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        self._inputs.clear();
        if !open {
            (self.filter, self.base) = (None, None);
            return;
        }
        let filter = input_state(window, cx, strings::FILTER);
        let base = input_state(window, cx, strings::DEFAULT_BRANCHES);
        let held = base_branch(&self.project_id, cx);
        base.update(cx, |base, cx| base.set_value(held, window, cx));
        self._inputs = vec![
            cx.observe(&filter, |_, _, cx| cx.notify()),
            cx.observe(&base, |this, base, cx| {
                let typed = base.read(cx).value().trim().to_owned();
                if typed != base_branch(&this.project_id, cx) {
                    remember(BASE_BRANCHES, &this.project_id, json!(typed), cx);
                    // The branch bar shows it and hands it to the message box.
                    this.context.update(cx, |_, cx| cx.notify());
                }
            }),
        ];
        (self.filter, self.base) = (Some(filter), Some(base));
    }

    pub fn render_list(&self, cx: &mut Context<Self>) -> Div {
        let theme = Theme::installed(cx).clone();
        let choices = self.choices.as_deref().unwrap_or_default();
        let selection = self.selection(cx);
        let heading = |text: &'static str| {
            div()
                .px_2()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.colors.muted_foreground)
                .child(text)
        };
        let filter = self
            .filter
            .as_ref()
            .filter(|_| choices.len() > FILTER_ABOVE);
        let text = filter.map(|filter| filter.read(cx).value().to_string());
        let text = text.unwrap_or_default();
        let shown = choices
            .iter()
            .filter(|choice| rules::matches(choice, &text));
        let rows: Vec<_> = shown
            .map(|choice| {
                let path = choice.path.clone();
                let detail = choice.relative.clone().filter(|it| *it != choice.name);
                let toggle = cx.listener(move |this, on: &bool, _, cx| {
                    let choices = this.choices.as_deref().unwrap_or_default();
                    let selected = this.selection(cx).selected;
                    let next = rules::toggled(choices, &selected, &path, *on);
                    this.choose(next, cx);
                });
                h_flex()
                    .px_2()
                    .py_1()
                    .gap_2()
                    .min_w_0()
                    .child(
                        Checkbox::new(SharedString::from(choice.path.clone()))
                            .label(choice.name.clone())
                            .checked(selection.selected.contains(&choice.path))
                            .on_click(toggle),
                    )
                    .children(detail.map(|detail| {
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(theme.colors.muted_foreground)
                            .child(detail)
                    }))
            })
            .collect();
        let all: Vec<String> = choices.iter().map(|choice| choice.path.clone()).collect();
        let has_chosen = self.context.read(cx).new_thread().repositories.is_some();
        let button = |id: &'static str, label: &'static str| {
            Button::new(id)
                .label(label)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm)
        };
        v_flex()
            .w(px(300.))
            .gap_2()
            .text_sm()
            .children(filter.map(|filter| {
                InputField::new("repositories-filter", filter.clone())
                    .aria_label(strings::FILTER)
                    .size(InputSize::Sm)
            }))
            .child(heading(if selection.needs_choice {
                strings::CHOOSE_FIRST
            } else {
                strings::EACH_ITS_OWN
            }))
            .when(rows.is_empty(), |list| {
                list.child(
                    div()
                        .px_2()
                        .text_color(theme.colors.muted_foreground)
                        .child(strings::NO_MATCH),
                )
            })
            .child(
                v_flex()
                    .id("repositories-list")
                    .max_h(px(280.))
                    .overflow_y_scroll()
                    .children(rows),
            )
            .when_some(
                self.base.clone().filter(|_| self.names_base),
                |list, base| {
                    list.child(heading(strings::START_FROM)).child(
                        InputField::new("repositories-base", base)
                            .aria_label(strings::BASE_BRANCH)
                            .size(InputSize::Sm),
                    )
                },
            )
            .child(
                h_flex()
                    .gap_1()
                    .pt_1()
                    .border_t_1()
                    .border_color(theme.colors.border)
                    .child(
                        button("repositories-all", strings::SELECT_ALL)
                            .disabled(selection.selected.len() == all.len())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.choose(all.clone(), cx);
                            })),
                    )
                    .child(
                        button("repositories-none", strings::SELECT_NONE)
                            .disabled(has_chosen && selection.selected.is_empty())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.choose(Vec::new(), cx);
                            })),
                    ),
            )
    }
}

impl Render for Repositories {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.has_choices() {
            return div();
        }
        let selection = self.selection(cx);
        let hint = strings::IN_NEW_WORKTREE.replace("{selection}", &selection.label);
        let warning = Theme::installed(cx).colors.warning_foreground;
        let view = cx.entity();
        div().min_w_0().child(
            Popover::new("worktree-repositories")
                .trigger(
                    KitButton::new("worktree-repositories-button")
                        .icon(IconName::FolderGit)
                        .label(selection.label)
                        .accessibility_label(hint)
                        .ghost()
                        .xsmall()
                        .disabled(self.choices.is_none())
                        .when(selection.needs_choice, |button| button.text_color(warning)),
                )
                .open(self.filter.is_some())
                .on_open_change(cx.listener(|this, open: &bool, window, cx| {
                    this.on_open(*open, window, cx);
                }))
                .content(move |_, _, cx| view.update(cx, |this, cx| this.render_list(cx))),
        )
    }
}
