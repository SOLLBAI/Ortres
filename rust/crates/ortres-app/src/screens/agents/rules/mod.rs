//! Screen A5 (Agents: rules of a team), a page of the team panel.

mod file;
mod strings;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::input::InputEvent;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use self::file::RuleFile;
use self::strings as s;
use super::fields::controls::{Block, problem};
use super::kit::{panel_section, pressable};
use super::strings::{UNDO, with};
use super::toast::PageToast;
use super::workspace::document::{by_id, group, list, some_text, text};
use super::workspace::rules::{
    self, FILE_LIMIT, FILE_MAX, FILES, FileProblem, RULE_LIMIT, RULE_MAX, RULES,
};
use super::workspace::{Workspace, new_id};
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, DraftInput, IconButton, Switch};

pub const SCREEN_ID: &str = "A5";
pub const IMPLEMENTED: bool = true;

/// This part has no address of its own; it opens on the Agents page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    super::render(shell, window, cx)
}

/// The lines the box for a rule has at least and at most. A rule of full length fits.
const ROWS: (usize, usize) = (3, 14);

/// The box to type a rule in; Enter saves and Escape leaves it as it was.
struct RuleLine {
    /// The rule that changes; `None` for a new one.
    rule: Option<String>,
    line: Block,
    _enter: Subscription,
}

pub struct RulesPanel {
    workspace: Entity<Workspace>,
    team: String,
    typing: Option<RuleLine>,
    file: Option<Entity<RuleFile>>,
    toast: Entity<PageToast>,
    _workspace: Subscription,
}

fn file_message(problem: FileProblem, name: &str) -> String {
    let words = match problem {
        FileProblem::NotMarkdown => s::NOT_MARKDOWN.to_owned(),
        FileProblem::Empty => s::EMPTY.to_owned(),
        FileProblem::TooLong => with(s::TOO_LONG, "count", &FILE_MAX.to_string()),
        FileProblem::TooMany => with(s::TOO_MANY, "count", &FILE_LIMIT.to_string()),
        FileProblem::NameTaken => s::NAME_TAKEN.to_owned(),
    };
    with(&words, "name", name)
}

/// The name of a picked file and its text; `None` for one that is too long to read.
fn read_file(path: &PathBuf) -> (String, Option<String>) {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    // A UTF-8 character takes at most 4 bytes, so a larger file is too long without reading it.
    let fits = std::fs::metadata(path).is_ok_and(|file| file.len() <= FILE_MAX as u64 * 4);
    let content = fits
        .then(|| std::fs::read(path).ok())
        .flatten()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    (name, content)
}

impl RulesPanel {
    pub fn new(workspace: Entity<Workspace>, team: String, cx: &mut Context<Self>) -> Self {
        let follow = cx.observe(&workspace, |_, _, cx| cx.notify());
        Self {
            workspace,
            team,
            typing: None,
            file: None,
            toast: cx.new(|_| PageToast::default()),
            _workspace: follow,
        }
    }

    fn items<'a>(&self, key: &str, cx: &'a App) -> &'a [Value] {
        group(self.workspace.read(cx).doc(), &self.team)
            .map(|group| list(group, key))
            .unwrap_or_default()
    }

    fn edit(&self, edit: impl Fn(&mut Value, &str) + 'static, cx: &mut App) {
        let team = self.team.clone();
        self.workspace.update(cx, |workspace, cx| {
            workspace.edit(move |doc| edit(doc, &team), cx);
        });
    }

    /// Opens the line of a rule, or of a new one.
    pub fn write(&mut self, rule: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let before = match &rule {
            Some(id) => match by_id(self.items(RULES, cx), id) {
                Some(rule) => text(rule, "text").to_owned(),
                None => return,
            },
            None => String::new(),
        };
        let line = Block::growing(
            &before,
            s::RULE_EXAMPLE,
            ROWS,
            window,
            cx,
            |this: &mut Self, typed, window, cx| {
                if let Some(typing) = &this.typing {
                    typing
                        .line
                        .follow(&rules::cut(&typed, RULE_MAX), window, cx);
                }
                cx.notify();
            },
        );
        let enter = cx.subscribe_in(&line.state, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                this.save_line(window, cx);
            }
        });
        line.state.update(cx, |state, cx| state.focus(window, cx));
        self.typing = Some(RuleLine {
            rule,
            line,
            _enter: enter,
        });
        cx.notify();
    }

    /// The typed rule, and whether the team already has it.
    fn typed(&self, cx: &App) -> (String, bool) {
        let Some(typing) = &self.typing else {
            return (String::new(), false);
        };
        let typed = rules::clean(&typing.line.state.read(cx).value());
        let known = self.items(RULES, cx).iter().any(|rule| {
            some_text(rule, "id") != typing.rule.as_deref()
                && rules::same(text(rule, "text"), &typed)
        });
        (typed, known)
    }

    fn save_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (typed, known) = self.typed(cx);
        if typed.is_empty() || known {
            return;
        }
        match self.typing.as_ref().and_then(|typing| typing.rule.clone()) {
            Some(id) => {
                let change = json!({ "text": typed });
                self.edit(
                    move |doc, team| rules::patch(doc, team, RULES, &id, &change),
                    cx,
                );
                self.typing = None;
            }
            None => {
                let id = new_id();
                self.edit(move |doc, team| rules::add_rule(doc, team, &id, &typed), cx);
                if let Some(typing) = &self.typing {
                    typing.line.follow("", window, cx);
                }
            }
        }
        cx.notify();
    }

    /// Takes a rule or a file away, with a way to put it back where it was.
    fn remove(
        &mut self,
        key: &'static str,
        id: &str,
        said: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        let items = self.items(key, cx);
        let Some(index) = items.iter().position(|item| text(item, "id") == id) else {
            return;
        };
        let item = items[index].clone();
        let id = id.to_owned();
        self.edit(move |doc, team| rules::remove(doc, team, key, &id), cx);
        let (workspace, team) = (self.workspace.clone(), self.team.clone());
        self.toast.update(cx, |toast, cx| {
            toast.offer(
                said,
                UNDO,
                move |cx| {
                    let (team, item) = (team.clone(), item.clone());
                    workspace.update(cx, |workspace, cx| {
                        workspace.edit(move |doc| rules::insert(doc, &team, key, &item, index), cx);
                    });
                },
                cx,
            );
        });
    }

    /// Asks for Markdown files. `replaces` is the file that a picked one takes the place of.
    fn pick(&mut self, replaces: Option<String>, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: replaces.is_none(),
            prompt: Some(s::UPLOAD.into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await {
                let _ = this.update(cx, |this, cx| this.take(paths, replaces, cx));
            }
        })
        .detach();
    }

    fn take(&mut self, paths: Vec<PathBuf>, replaces: Option<String>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let files = cx
                .background_spawn(async move { paths.iter().map(read_file).collect::<Vec<_>>() })
                .await;
            let _ = this.update(cx, |this, cx| {
                for (name, content) in files {
                    this.take_file(&name, content.as_deref(), replaces.as_deref(), cx);
                }
            });
        })
        .detach();
    }

    fn take_file(
        &mut self,
        name: &str,
        content: Option<&str>,
        replaces: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let others: Vec<&Value> = self
            .items(FILES, cx)
            .iter()
            .filter(|file| some_text(file, "id") != replaces)
            .collect();
        let wrong = match content {
            Some(content) => rules::file_problem(name, content, &others),
            None => Some(FileProblem::TooLong),
        };
        if let Some(wrong) = wrong {
            let words = file_message(wrong, name);
            self.toast.update(cx, |toast, cx| toast.error(words, cx));
            return;
        }
        let id = replaces.map_or_else(new_id, str::to_owned);
        let file = rules::new_file(&id, name, content.unwrap_or_default());
        if replaces.is_some() {
            self.edit(
                move |doc, team| rules::patch(doc, team, FILES, &id, &file),
                cx,
            );
        } else {
            self.edit(
                move |doc, team| rules::insert(doc, team, FILES, &file, usize::MAX),
                cx,
            );
        }
    }

    fn open_file(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = by_id(self.items(FILES, cx), id).cloned() else {
            return;
        };
        let (workspace, team) = (self.workspace.clone(), self.team.clone());
        let dialog = cx.new(|cx| RuleFile::new(workspace, team, file, window, cx));
        cx.subscribe(&dialog, |this, _, _: &file::Closed, cx| {
            this.file = None;
            cx.notify();
        })
        .detach();
        self.file = Some(dialog);
        cx.notify();
    }

    fn draw_line(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let typing = self.typing.as_ref()?;
        let (typed, known) = self.typed(cx);
        let heading = typing
            .rule
            .as_deref()
            .and_then(|id| {
                let mut rules = self.items(RULES, cx).iter();
                rules.position(|rule| text(rule, "id") == id)
            })
            .map_or_else(
                || s::ADD_RULE.to_owned(),
                |index| with(s::EDIT_RULE, "number", &(index + 1).to_string()),
            );
        let used = rules::length(&typing.line.state.read(cx).value());
        let used = with(s::USED_OF, "count", &used.to_string());
        Some(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_2()
                .py_1()
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        cx.stop_propagation();
                        this.typing = None;
                        cx.notify();
                    }
                }))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.colors.muted_foreground)
                        .child(heading),
                )
                .child(
                    DraftInput::new("rule-text", typing.line.state.clone(), s::RULE_EXAMPLE)
                        .height(px(72.), px(320.))
                        .aria_label(s::RULE)
                        .invalid(known),
                )
                .when(known, |this| this.child(problem(s::ALREADY_THERE, theme)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .text_size(theme.typography.text_3xs)
                                .text_color(theme.colors.muted_foreground)
                                .child(with(&used, "limit", &RULE_MAX.to_string())),
                        )
                        .child(
                            Button::new("rule-cancel")
                                .label(s::CANCEL)
                                .variant(ButtonVariant::GhostMuted)
                                .size(ButtonSize::Xs)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.typing = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("rule-save")
                                .label(s::SAVE)
                                .size(ButtonSize::Xs)
                                .disabled(typed.is_empty() || known)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_line(window, cx);
                                })),
                        ),
                ),
        )
    }

    fn draw_rule(
        &self,
        index: usize,
        rule: &Value,
        can_edit: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = text(rule, "id").to_owned();
        let typed_here = self
            .typing
            .as_ref()
            .is_some_and(|typing| typing.rule.as_ref() == Some(&id));
        if typed_here {
            return div().children(self.draw_line(theme, cx)).into_any_element();
        }
        let number = (index + 1).to_string();
        let group = SharedString::from(format!("rule-{id}"));
        let row = div()
            .group(group.clone())
            .min_h(px(44.))
            .flex()
            .items_start()
            .gap_2()
            .py(px(6.))
            .child(
                div()
                    .w(px(20.))
                    .flex_none()
                    .pt_1()
                    .text_xs()
                    .text_color(theme.colors.muted_foreground)
                    .child(number.clone()),
            );
        let (edited, removed) = (id.clone(), id.clone());
        row.child(
            div()
                .flex_1()
                .min_w_0()
                .pt_1()
                .child(
                    div()
                        .text_xs()
                        .line_height(relative(1.625))
                        .child(text(rule, "text").to_owned()),
                )
                .when(rule.get("addedBy").is_some(), |this| {
                    this.child(
                        div()
                            .text_size(theme.typography.text_3xs)
                            .text_color(theme.colors.muted_foreground)
                            .child(s::FROM_CHAT),
                    )
                }),
        )
        .when(can_edit, |this| {
            this.child(
                div()
                    .id(SharedString::from(format!("rule-actions-{id}")))
                    .focusable()
                    .flex_none()
                    .flex()
                    .opacity(0.)
                    .group_hover(group, |style| style.opacity(1.))
                    .in_focus(|style| style.opacity(1.))
                    .child(
                        IconButton::new(format!("rule-edit-{id}"), IconName::Pencil)
                            .label(with(s::EDIT_RULE, "number", &number))
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::IconSm)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.write(Some(edited.clone()), window, cx);
                            })),
                    )
                    .child(
                        IconButton::new(format!("rule-remove-{id}"), IconName::Trash)
                            .label(with(s::REMOVE_RULE, "number", &number))
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::IconSm)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.remove(RULES, &removed, s::RULE_REMOVED, cx);
                            })),
                    ),
            )
        })
        .into_any_element()
    }

    fn draw_rules(&self, can_edit: bool, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let rules = self.items(RULES, cx).to_vec();
        let adding = self
            .typing
            .as_ref()
            .is_some_and(|typing| typing.rule.is_none());
        let full = rules.len() >= RULE_LIMIT;
        let count = with(s::COUNT_OF, "count", &rules.len().to_string());
        let count = div()
            .text_size(theme.typography.text_3xs)
            .text_color(theme.colors.muted_foreground)
            .child(with(&count, "limit", &RULE_LIMIT.to_string()))
            .into_any_element();
        panel_section(Some(s::RULES.into()), Some(count), theme)
            .when(rules.is_empty() && !adding, |this| {
                this.child(
                    div()
                        .pb_2()
                        .text_xs()
                        .text_color(theme.colors.muted_foreground)
                        .child(s::FIRST_RULE),
                )
            })
            .children(
                rules
                    .iter()
                    .enumerate()
                    .map(|(index, rule)| self.draw_rule(index, rule, can_edit, theme, cx)),
            )
            .when(can_edit && adding && !full, |this| {
                this.children(self.draw_line(theme, cx))
            })
            .when(can_edit && (!adding || full), |this| {
                this.child(
                    div().mt_2().flex().child(
                        Button::new("rule-add")
                            .label(s::ADD_RULE)
                            .icon(IconName::Plus)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Xs)
                            .disabled(full)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.write(None, window, cx)),
                            ),
                    ),
                )
            })
    }

    fn draw_file(
        &self,
        file: &Value,
        can_edit: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = text(file, "id").to_owned();
        let name = text(file, "name").to_owned();
        let always = text(file, "sending") == "always";
        let too_long = rules::too_long_to_send(text(file, "content"));
        let opened = id.clone();
        let row = div().min_h(px(52.)).flex().items_center().gap_3().child(
            pressable(SharedString::from(format!("rule-file-{id}")), theme)
                .aria_label(name.clone())
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_3()
                .rounded(theme.sizes.radius_md)
                .py(px(6.))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_file(&opened, window, cx);
                }))
                .child(
                    Icon::new(IconName::FileText)
                        .size(px(18.))
                        .text_color(theme.colors.muted_foreground),
                )
                .child(
                    div()
                        .min_w_0()
                        .child(div().truncate().text_xs().child(name.clone()))
                        .child(
                            div()
                                .text_size(theme.typography.text_3xs)
                                .text_color(theme.colors.muted_foreground)
                                .child(if always {
                                    s::ALWAYS_SENT
                                } else {
                                    s::READ_WHEN_NEEDED
                                }),
                        ),
                ),
        );
        if !can_edit {
            return row;
        }
        let view = cx.weak_entity();
        row.child(
            KitButton::new(SharedString::from(format!("rule-file-menu-{id}")))
                .ghost()
                .with_size(Size::Small)
                .icon(IconName::Ellipsis)
                .accessibility_label(with(s::ACTIONS_FOR, "name", &name))
                .dropdown_menu(move |menu, _, _| {
                    let act = |act: fn(&mut Self, &str, &mut Window, &mut Context<Self>)| {
                        let (view, id) = (view.clone(), id.clone());
                        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                            let _ = view.update(cx, |this, cx| act(this, &id, window, cx));
                        }
                    };
                    let sending = if always {
                        PopupMenuItem::new(s::READ_WHEN_NEEDED)
                    } else if too_long {
                        PopupMenuItem::new(s::TOO_LONG_TO_SEND).disabled(true)
                    } else {
                        PopupMenuItem::new(s::ALWAYS_SEND)
                    };
                    menu.item(PopupMenuItem::new(s::OPEN).on_click(act(Self::open_file)))
                        .item(sending.on_click(act(Self::turn_sending)))
                        .item(
                            PopupMenuItem::new(s::REPLACE).on_click(act(|this, id, _, cx| {
                                this.pick(Some(id.to_owned()), cx);
                            })),
                        )
                        .item(PopupMenuItem::new(s::REMOVE).danger().on_click(act(
                            |this, id, _, cx| {
                                let name = by_id(this.items(FILES, cx), id)
                                    .map(|file| text(file, "name").to_owned())
                                    .unwrap_or_default();
                                this.remove(FILES, id, with(s::REMOVED, "name", &name), cx);
                            },
                        )))
                }),
        )
    }

    /// Between "Always sent" and "Read when needed".
    fn turn_sending(&mut self, id: &str, _: &mut Window, cx: &mut Context<Self>) {
        let always =
            by_id(self.items(FILES, cx), id).is_some_and(|file| text(file, "sending") == "always");
        let change = json!({ "sending": if always { "when-needed" } else { "always" } });
        let id = id.to_owned();
        self.edit(
            move |doc, team| rules::patch(doc, team, FILES, &id, &change),
            cx,
        );
    }

    fn draw_files(&self, can_edit: bool, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let files = self.items(FILES, cx).to_vec();
        let upload = can_edit.then(|| {
            Button::new("rule-upload")
                .label(s::UPLOAD)
                .icon(IconName::Upload)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .on_click(cx.listener(|this, _, _, cx| this.pick(None, cx)))
                .into_any_element()
        });
        let ring = theme.colors.ring;
        let body = div()
            .rounded(theme.sizes.radius_lg)
            .border_1()
            .border_color(theme.colors.transparent)
            .when(can_edit, |this| {
                this.drag_over::<ExternalPaths>(move |style, _, _, _| style.border_color(ring))
                    .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                        this.take(paths.paths().to_vec(), None, cx);
                    }))
            })
            .when(files.is_empty(), |this| {
                this.child(
                    div()
                        .py_2()
                        .text_xs()
                        .text_color(theme.colors.muted_foreground)
                        .child(if can_edit { s::DROP_FILE } else { s::NO_FILES }),
                )
            })
            .children(
                files
                    .iter()
                    .map(|file| self.draw_file(file, can_edit, theme, cx)),
            );
        panel_section(Some(s::FILES.into()), upload, theme).child(body)
    }
}

impl Render for RulesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let workspace = self.workspace.read(cx);
        let can_edit = workspace.can_edit();
        let from_chat = group(workspace.doc(), &self.team)
            .is_some_and(|group| group.get("rulesFromChat") != Some(&json!(false)));
        div()
            .child(self.draw_rules(can_edit, &theme, cx))
            .child(self.draw_files(can_edit, &theme, cx))
            .when(can_edit, |this| {
                this.child(
                    panel_section(None, None, &theme).child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .min_w_0()
                                    .child(div().text_xs().child(s::FROM_AGENTS))
                                    .child(
                                        div()
                                            .text_size(theme.typography.text_3xs)
                                            .text_color(theme.colors.muted_foreground)
                                            .child(s::FROM_AGENTS_DETAIL),
                                    ),
                            )
                            .child(
                                Switch::new("rules-from-chat")
                                    .aria_label(s::FROM_AGENTS)
                                    .checked(from_chat)
                                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                        let change = json!({ "rulesFromChat": checked });
                                        let team = this.team.clone();
                                        this.workspace.update(cx, |workspace, cx| {
                                            workspace.update_group(&team, change, cx);
                                        });
                                    })),
                            ),
                    ),
                )
            })
            .children(self.file.clone())
            .child(self.toast.clone())
    }
}
