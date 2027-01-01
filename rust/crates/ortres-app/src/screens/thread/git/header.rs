//! The breadcrumb of the thread page: project, parent thread, title and its menu
//! (`ChatHeader.tsx`).

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::h_flex;
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::input::{Escape, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Sizable as _, WindowExt as _};
use gpui_kit::*;
use ortres_client::store::Row;
use serde_json::Value;

use super::place::Place;
use super::strings;
use crate::data::{LOCAL_ENVIRONMENT, ORCHESTRATION_OPERATE};
use crate::live::Live;
use crate::live::commands::{dispatch, holds, notify_failure};
use crate::screens::add_project;
use crate::screens::thread::page::{NewThread, ThreadContext, ThreadEvent};
use crate::shell::navigate;
use crate::shell::sidebar::commands::Op;
use crate::shell::sidebar::menu::{OnPick, Pick, fill};
use crate::shell::sidebar::picker::{Item, Picker, PickerEvent};
use crate::shell::sidebar::{self, SidebarView, encode, project_settings};
use crate::theme::Theme;
use crate::ui::input::input_state;
use crate::ui::{Badge, BadgeSize, BadgeVariant, InputField, InputSize, Tooltip};

/// The value of the row that adds a project; ids never have a colon.
const ADD: &str = "add:project";

/// What leaving the title field does (`resolveRenameCommit`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Renamed {
    To(String),
    Empty,
    Same,
}

pub(super) fn renamed(text: &str, held: &str) -> Renamed {
    match text.trim() {
        "" => Renamed::Empty,
        title if title == held => Renamed::Same,
        title => Renamed::To(title.to_owned()),
    }
}

/// The thread that this one was started from, as a side chat or as a subagent.
pub(super) fn parent_id(thread: &Row) -> Option<&str> {
    let lineage = thread.get("lineage")?;
    let side_chat = lineage.get("sideChat") == Some(&Value::Bool(true));
    let relation = lineage.get("relationshipToParent").and_then(Value::as_str);
    let parent = lineage.get("parentThreadId")?.as_str()?;
    (side_chat || relation == Some("subagent")).then_some(parent)
}

struct Rename {
    input: Entity<InputState>,
    _input: Subscription,
}

pub struct Header {
    context: Entity<ThreadContext>,
    /// `None` on recorded data, whose menu would act on nothing.
    sidebar: Option<Entity<SidebarView>>,
    place: Place,
    parent: Option<(String, String)>,
    rename: Option<Rename>,
    picker: Option<(Entity<Picker>, Subscription)>,
    recorded: bool,
    _context: Subscription,
}

impl Header {
    pub fn new(
        context: Entity<ThreadContext>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let theme = Theme::installed(cx).clone();
        let sidebar = Live::get(cx)
            .is_some()
            .then(|| sidebar::shared(&theme, window, cx));
        let changed = cx.observe(&context, |this, _, cx| this.follow(cx));
        let mut this = Self {
            context,
            sidebar,
            place: Place::default(),
            parent: None,
            rename: None,
            picker: None,
            recorded: false,
            _context: changed,
        };
        this.follow(cx);
        this
    }

    pub fn recorded(
        context: Entity<ThreadContext>,
        place: Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::new(context, window, cx);
        this.place = place;
        this.recorded = true;
        this
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        if self.recorded {
            return;
        }
        let place = Place::read(self.context.read(cx), cx);
        let parent = place.thread.as_ref().and_then(parent_id).map(|id| {
            let shell = Live::get(cx).and_then(Live::shell);
            let snapshot = shell.as_ref().and_then(|shell| shell.snapshot.as_ref());
            let row = snapshot.and_then(|it| it.threads.iter().find(|row| row.id() == id));
            let title = row.and_then(|row| row.str("title"));
            let title = title.unwrap_or(strings::PARENT_THREAD);
            (id.to_owned(), title.to_owned())
        });
        if place != self.place || parent != self.parent {
            self.place = place;
            self.parent = parent;
            cx.notify();
        }
    }

    fn title(&self) -> String {
        let thread = self.place.thread.as_ref();
        let title = thread.and_then(|thread| thread.str("title"));
        title.unwrap_or(strings::NEW_THREAD).to_owned()
    }

    fn project_name(&self) -> Option<String> {
        let project = self.place.project.as_ref()?;
        Some(if self.place.is_scratch() {
            strings::NO_PROJECT.to_owned()
        } else {
            project.str("title").unwrap_or_default().to_owned()
        })
    }

    fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !holds(cx, ORCHESTRATION_OPERATE) {
            return;
        }
        let title = self.title();
        let input = input_state(window, cx, strings::THREAD_TITLE);
        input.update(cx, |input, cx| {
            input.set_value(title, window, cx);
            input.focus(window, cx);
        });
        let done = cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::PressEnter { .. } | InputEvent::Blur => this.finish_rename(window, cx),
            InputEvent::Change | InputEvent::Focus => {}
        });
        self.rename = Some(Rename {
            input,
            _input: done,
        });
        cx.notify();
    }

    fn finish_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(rename), Some(thread)) = (self.rename.take(), &self.place.thread) else {
            return;
        };
        cx.notify();
        match renamed(&rename.input.read(cx).value(), &self.title()) {
            Renamed::Same => {}
            Renamed::Empty => {
                window.push_notification(Notification::warning(strings::EMPTY_TITLE), cx);
            }
            Renamed::To(title) => {
                let command = Op::Rename { title }.payload(thread.id());
                let handle = window.window_handle();
                dispatch(cx, command, move |_, answer, cx| {
                    if let Err(error) = answer {
                        notify_failure(handle, strings::RENAME_FAILED, &error, cx);
                    }
                });
            }
        }
    }

    fn pick(&mut self, pick: Pick, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(sidebar), Some(thread)) = (&self.sidebar, &self.place.thread) else {
            return;
        };
        match pick {
            Pick::Find => {
                self.context.update(cx, |_, cx| cx.emit(ThreadEvent::Find));
            }
            Pick::Rename => self.start_rename(window, cx),
            pick => sidebar.update(cx, |sidebar, cx| {
                sidebar.pick_one(thread.id(), pick, window, cx);
            }),
        }
    }

    /// The menu of the title, which a right click on the row opens too.
    fn menu(
        &self,
        cx: &mut Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let view = cx.weak_entity();
        let on_pick: OnPick = {
            let view = view.clone();
            Rc::new(move |pick, window, cx| {
                let _ = view.update(cx, |this, cx| this.pick(pick, window, cx));
            })
        };
        move |menu, window, cx| {
            let entries = view.read_with(cx, |this, cx| {
                let id = this.place.thread.as_ref()?.id();
                Some(this.sidebar.as_ref()?.read(cx).header_menu(id, cx))
            });
            match entries {
                Ok(Some(entries)) => fill(menu, &entries, &on_pick, window, cx),
                Ok(None) => {
                    let project = view.read_with(cx, |this, _| {
                        this.place.project.as_ref().map(|row| row.id().to_owned())
                    });
                    let project = project.ok().flatten();
                    menu.item(
                        PopupMenuItem::new(strings::PROJECT_SETTINGS)
                            .icon(IconName::Settings)
                            .on_click(move |_, _, cx| project_settings(project.as_deref(), cx)),
                    )
                }
                Err(_) => menu,
            }
        }
    }

    fn open_picker(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        if !open {
            self.picker = None;
            return;
        }
        let shell = Live::get(cx).and_then(Live::shell);
        let snapshot = shell.as_ref().and_then(|shell| shell.snapshot.as_ref());
        let held = self.place.project.as_ref().map(Row::id);
        let mut items: Vec<Item> = snapshot
            .into_iter()
            .flat_map(|snapshot| snapshot.projects.iter())
            .filter(|project| project.get("isScratch") != Some(&Value::Bool(true)))
            .map(|project| {
                let title = project.str("title").unwrap_or_default().to_owned();
                Item::new(project.id().to_owned(), title)
                    .icon(IconName::Folder)
                    .selected(held == Some(project.id()))
            })
            .collect();
        items.sort_by_key(|item| item.label.to_lowercase());
        items.push(
            Item::new(ADD, strings::ADD_PROJECT)
                .icon(IconName::FolderPlus)
                .always(),
        );
        let picker = cx.new(|cx| {
            Picker::new(
                strings::SEARCH_PROJECTS,
                strings::NO_MATCHING_PROJECTS,
                items,
                window,
                cx,
            )
        });
        let picked = cx.subscribe(&picker, |this, _, event, cx| {
            if let PickerEvent::Picked { value, .. } = event {
                this.picker = None;
                this.choose_project(value, cx);
                cx.notify();
            }
        });
        self.picker = Some((picker, picked));
    }

    /// A new thread moves to the project; a sent one stays, and a new one starts there.
    fn choose_project(&self, id: &str, cx: &mut Context<Self>) {
        if id == ADD {
            add_project::request(add_project::Start::Machine, cx);
        } else if self.place.project.as_ref().map(Row::id) == Some(id) {
            // Already there.
        } else if self.place.thread.is_some() {
            // The list holds the projects of the machine the page is on.
            let data = Live::get(cx).and_then(Live::data);
            let machine = data.and_then(|data| data.active_id()).unwrap_or_default();
            let path = format!("/new?project={}", encode(id));
            navigate(format!("{path}&environment={}", encode(&machine)), cx);
        } else {
            let next = NewThread {
                project_id: Some(id.to_owned()),
                ..NewThread::default()
            };
            self.context
                .update(cx, |context, cx| context.set_new_thread(next, cx));
        }
    }

    fn render_project(&self, name: String, cx: &mut Context<Self>) -> impl IntoElement {
        let picker = self.picker.as_ref().map(|(picker, _)| picker.clone());
        let trigger = KitButton::new("header-project")
            .icon(IconName::Folder)
            .child(cut(name))
            .child(
                Icon::new(IconName::ChevronDown)
                    .size(px(12.))
                    .flex_shrink_0(),
            )
            .ghost()
            .xsmall()
            .px_0()
            .gap_1()
            .max_w(px(200.))
            .accessibility_label(strings::CHANGE_PROJECT)
            .tooltip(strings::CHANGE_PROJECT);
        Popover::new("header-project-picker")
            .trigger(trigger)
            .open(picker.is_some())
            .on_open_change(cx.listener(|this, open: &bool, window, cx| {
                this.open_picker(*open, window, cx);
            }))
            .content(move |_, _, _| div().children(picker.clone()))
    }

    fn render_title(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let title = self.title();
        if let Some(rename) = &self.rename {
            return div()
                .flex_1()
                .min_w(px(40.))
                .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                    this.rename = None;
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(
                    InputField::new("header-title", rename.input.clone())
                        .size(InputSize::Sm)
                        .aria_label(strings::THREAD_TITLE),
                )
                .into_any_element();
        }
        if self.place.thread.is_none() {
            return div()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.colors.foreground)
                .child(title)
                .into_any_element();
        }
        let button = KitButton::new("header-title")
            .child(cut(title.clone()))
            .ghost()
            .xsmall()
            .px_0()
            .w_full()
            .dropdown_caret(true)
            .accessibility_label(strings::THREAD_ACTIONS.replace("{title}", &title))
            .tooltip(title)
            .dropdown_menu(self.menu(cx));
        // The menu puts the button in a box that does not give way; this one does.
        div()
            .min_w(px(40.))
            .max_w(px(360.))
            .child(button)
            .into_any_element()
    }
}

/// A name that ends in dots where the bar is too narrow; a button's own label is cut off.
fn cut(name: String) -> Div {
    div().min_w_0().truncate().child(name)
}

impl Render for Header {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let muted = theme.colors.muted_foreground;
        let slash = move || div().flex_shrink_0().text_color(muted).child("/");
        let mut row = h_flex()
            .id("thread-header")
            .role(Role::Navigation)
            .aria_label("Thread breadcrumb")
            .flex_1()
            .min_w_0()
            .gap_3()
            .font_weight(FontWeight::MEDIUM)
            .overflow_hidden();
        if let Some(name) = self.project_name() {
            row = row.child(self.render_project(name, cx)).child(slash());
        }
        if let Some((id, title)) = self.parent.clone() {
            let environment = self.context.read(cx).environment_id();
            let path = format!("/{}/{id}", environment.unwrap_or(LOCAL_ENVIRONMENT));
            row = row
                .child(
                    KitButton::new("header-parent")
                        .child(cut(title.clone()))
                        .ghost()
                        .xsmall()
                        .flex_shrink_1()
                        .min_w(px(40.))
                        .max_w(px(160.))
                        .accessibility_label(strings::OPEN_PARENT.replace("{title}", &title))
                        .tooltip(title)
                        .on_click(move |_, _, cx| navigate(path.clone(), cx)),
                )
                .child(slash());
        }
        let origin = self.place.thread.as_ref().and_then(|thread| {
            let label = thread.get("linkOrigin")?.get("label")?.as_str()?;
            Some(label.to_owned())
        });
        row.child(self.render_title(&theme, cx))
            .children(origin.map(|origin| {
                let detail = strings::LINK_ORIGIN_DETAIL.replace("{origin}", &origin);
                div()
                    .id("header-origin")
                    .flex_shrink_0()
                    .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
                    .child(
                        Badge::new(
                            "header-origin-badge",
                            strings::LINK_ORIGIN.replace("{origin}", &origin),
                        )
                        .variant(BadgeVariant::Info)
                        .size(BadgeSize::Sm),
                    )
            }))
            .context_menu(self.menu(cx))
    }
}
