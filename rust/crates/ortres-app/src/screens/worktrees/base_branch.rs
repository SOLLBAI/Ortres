//! Picks the branch that new worktrees start from (`WorktreeBaseBranchPicker.tsx`), for a form
//! such as that of a scheduled task.

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::button::Button as KitButton;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _};
use gpui_kit::*;
use serde_json::{Value, json};

use crate::live;
use crate::live::commands::reason;
use crate::screens::thread::git::bar::{RefPage, badge, base_label, new_ref_name, read_page};
use crate::screens::thread::git::strings;
use crate::shell::sidebar::picker::{Item, Picker, PickerEvent};
use crate::theme::Theme;
use crate::ui::{Switch, SwitchSize};

/// What the user chose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BaseBranchEvent {
    Branch(String),
    FromRemote(bool),
}

struct Open {
    view: Entity<Picker>,
    query: String,
    page: Option<RefPage>,
    loading_more: bool,
    error: Option<String>,
    _picked: Subscription,
}

pub struct BaseBranchPicker {
    /// The project's folder; without one there is nothing to pick from.
    cwd: Option<String>,
    branch: String,
    from_remote: bool,
    /// Whether the branch is one of a remote; `None` until the server said so.
    is_remote: Option<bool>,
    disabled: bool,
    open: Option<Open>,
    /// Only the answer to the latest question counts.
    asked: u64,
}

impl EventEmitter<BaseBranchEvent> for BaseBranchPicker {}

impl BaseBranchPicker {
    pub fn new(
        cwd: Option<String>,
        branch: String,
        from_remote: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        if let Some(cwd) = cwd.as_ref().filter(|_| !branch.is_empty()) {
            let request = json!({ "cwd": cwd, "query": branch, "limit": 10 });
            live::call(
                cx,
                "vcs.listRefs",
                request,
                |this: &mut Self, answer, cx| {
                    let page = answer.ok().and_then(read_page).unwrap_or_default();
                    let mut refs = page.refs.iter();
                    let found = refs.find(|item| item.name == this.branch);
                    this.is_remote = found.map(|item| item.is_remote).or(this.is_remote);
                    cx.notify();
                },
            );
        }
        Self {
            cwd,
            branch,
            from_remote,
            is_remote: None,
            disabled: false,
            open: None,
            asked: 0,
        }
    }

    pub fn set_disabled(&mut self, disabled: bool, cx: &mut Context<Self>) {
        if self.disabled != disabled {
            self.disabled = disabled;
            cx.notify();
        }
    }

    fn toggle(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        if !open {
            self.open = None;
            return;
        }
        let (search, none) = (strings::SEARCH_REFS, strings::NO_REFS);
        let view = cx.new(|cx| Picker::new(search, none, Vec::new(), window, cx));
        let picked = cx.subscribe(&view, |this, _, event, cx| match event {
            PickerEvent::Picked { value, .. } => this.pick(value, cx),
            PickerEvent::QueryChanged(query) => {
                if let Some(open) = &mut this.open {
                    query.as_str().clone_into(&mut open.query);
                }
                this.load(None, cx);
            }
            PickerEvent::EndReached => {
                let open = this.open.as_ref().filter(|open| !open.loading_more);
                let page = open.and_then(|open| open.page.as_ref());
                if let Some(cursor) = page.and_then(|page| page.next_cursor.clone()) {
                    this.load(Some(cursor), cx);
                }
            }
        });
        self.open = Some(Open {
            view,
            query: String::new(),
            page: None,
            loading_more: false,
            error: None,
            _picked: picked,
        });
        self.load(None, cx);
    }

    /// Asks for the refs that match the search, or for the page of them at `cursor`.
    fn load(&mut self, cursor: Option<Value>, cx: &mut Context<Self>) {
        let (Some(cwd), Some(open)) = (&self.cwd, &mut self.open) else {
            return;
        };
        let mut request = json!({ "cwd": cwd });
        let query = new_ref_name(&open.query);
        if !query.is_empty() {
            request["query"] = json!(query.chars().take(256).collect::<String>());
        }
        let more = cursor.is_some();
        if let Some(cursor) = cursor {
            request["cursor"] = cursor;
        }
        open.loading_more = more;
        self.asked += 1;
        let asked = self.asked;
        cx.notify();
        live::call(
            cx,
            "vcs.listRefs",
            request,
            move |this: &mut Self, answer, cx| {
                let current = this.asked == asked;
                let Some(open) = this.open.as_mut().filter(|_| current) else {
                    return;
                };
                open.loading_more = false;
                open.error = answer.as_ref().err().map(reason);
                if let Some(mut page) = answer.ok().and_then(read_page) {
                    if more && let Some(held) = open.page.take() {
                        let mut refs = held.refs;
                        refs.append(&mut page.refs);
                        page.refs = refs;
                    }
                    open.page = Some(page);
                }
                this.show(cx);
            },
        );
    }

    fn show(&self, cx: &mut Context<Self>) {
        cx.notify();
        let Some(open) = &self.open else {
            return;
        };
        let refs = open.page.iter().flat_map(|page| &page.refs);
        let items = refs
            .map(|item| {
                let row = Item::new(item.name.clone(), item.name.clone())
                    .selected(item.name == self.branch);
                match badge(item, self.cwd.as_deref()) {
                    Some(badge) => row.detail(badge),
                    None => row,
                }
            })
            .collect();
        open.view.update(cx, |view, cx| view.set_items(items, cx));
    }

    fn pick(&mut self, name: &str, cx: &mut Context<Self>) {
        let page = self.open.take().and_then(|open| open.page);
        let refs = page.iter().flat_map(|page| &page.refs);
        let picked = refs.into_iter().find(|item| item.name == name);
        self.is_remote = picked.map(|item| item.is_remote);
        self.branch = name.to_owned();
        cx.emit(BaseBranchEvent::Branch(name.to_owned()));
        cx.notify();
    }

    fn note(&self) -> Option<String> {
        let open = self.open.as_ref()?;
        if let Some(error) = &open.error {
            return Some(error.clone());
        }
        let Some(page) = &open.page else {
            return Some(strings::LOADING_REFS.to_owned());
        };
        if open.loading_more {
            return Some(strings::LOADING_MORE_REFS.to_owned());
        }
        page.next_cursor.as_ref().map(|_| {
            strings::SHOWING_REFS
                .replace("{shown}", &page.refs.len().to_string())
                .replace("{total}", &page.total_count.to_string())
        })
    }
}

impl Render for BaseBranchPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let muted = theme.colors.muted_foreground;
        let from_remote = self.from_remote && self.is_remote == Some(false);
        let label = if self.branch.is_empty() {
            strings::SELECT_REF.to_owned()
        } else {
            base_label(&self.branch, from_remote)
        };
        let list = self.open.as_ref().map(|open| open.view.clone());
        let note = self.note();
        let checked = self.from_remote;
        let view = cx.entity();
        let icon = |name| Icon::new(name).size(px(14.)).text_color(muted);
        Popover::new("base-branch")
            .trigger(
                KitButton::new("base-branch-button")
                    .outline()
                    .small()
                    .h(px(28.))
                    .w_full()
                    .accessibility_label(label.clone())
                    .disabled(self.disabled || self.cwd.is_none())
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .child(icon(IconName::GitBranch))
                            .child(div().flex_1().min_w_0().truncate().child(label))
                            .child(icon(IconName::ChevronDown)),
                    ),
            )
            .open(list.is_some())
            .on_open_change(cx.listener(|this, open: &bool, window, cx| {
                this.toggle(*open, window, cx);
            }))
            .content(move |_, _, _| {
                let view = view.clone();
                v_flex()
                    .gap_2()
                    .children(list.clone())
                    .child(
                        h_flex()
                            .justify_between()
                            .px_2()
                            .child(strings::START_FROM_REMOTE)
                            .child(
                                Switch::new("base-branch-remote")
                                    .aria_label(strings::START_FROM_REMOTE_LABEL)
                                    .size(SwitchSize::Sm)
                                    .checked(checked)
                                    .on_change(move |on, _, cx| {
                                        let on = *on;
                                        view.update(cx, |this, cx| {
                                            this.from_remote = on;
                                            cx.emit(BaseBranchEvent::FromRemote(on));
                                            cx.notify();
                                        });
                                    }),
                            ),
                    )
                    .children(
                        note.clone()
                            .map(|note| div().px_2().text_xs().text_color(muted).child(note)),
                    )
            })
    }
}
