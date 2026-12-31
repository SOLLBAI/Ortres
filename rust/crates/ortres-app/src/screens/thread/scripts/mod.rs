//! The scripts of a project: run one, add, change and delete them, and take over those of the
//! project's `t3.json` (`ProjectScriptsControl.tsx`).

mod editor;
mod rules;
mod strings;
#[cfg(test)]
mod tests;

use gpui_kit::assets::IconName;
use gpui_kit::base::h_flex;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Disableable as _, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_shared::project_scripts::{
    project_script_runtime_env, project_script_terminal_input, resolve_project_scripts,
};
use ortres_shared::t3_project_file::parse_t3_project_file;
use serde_json::{Map, Value, json};

use self::editor::Editor;
use self::rules::{Draft, Save, text};
use super::git::place::Place;
use super::page::{PanelTab, ThreadContext, ThreadEvent};
use super::panel::browser::{open_payload, show_page};
use super::panel::details::row;
use crate::data::{DataError, ORCHESTRATION_OPERATE, TERMINAL_OPERATE};
use crate::live::commands::{holds, notify, notify_failure};
use crate::live::{self, Live};
use crate::shell::shortcuts::{self, ModifierState, ShortcutContext};
use crate::theme::Theme;
use crate::ui::{ButtonSize, ButtonVariant, IconButton};

pub const SCREEN_ID: &str = "T10";
pub const IMPLEMENTED: bool = true;

const PROJECT_FILE: &str = "t3.json";
/// The web app keeps this choice in the browser, outside its settings.
const LAST_SCRIPTS: &str = "lastInvokedScriptByProjectId";

/// The scripts are a part of the thread page, so their address shows that page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

/// The row of the thread details.
pub fn row(context: &Entity<ThreadContext>, _: &mut Window, cx: &mut App) -> AnyView {
    let context = context.clone();
    cx.new(|cx| ScriptsRow::new(context, cx)).into()
}

/// The row with recorded scripts, for pictures.
pub fn recorded(cx: &mut App) -> AnyView {
    cx.new(|cx| {
        let route = crate::shell::route::Route::parse("/new");
        let context = cx.new(|cx| ThreadContext::new(&route, cx));
        let mut row = ScriptsRow::new(context, cx);
        let recorded = fixture();
        let list = |name: &str| recorded[name].as_array().cloned().unwrap_or_default();
        row.scripts = list("scripts");
        row.offered = rules::importable(&row.scripts, &list("fileScripts"));
        row
    })
    .into()
}

/// The dialog with a recorded script, for pictures.
pub fn recorded_editor(window: &mut Window, cx: &mut App) -> AnyView {
    let recorded = fixture();
    let script = &recorded["scripts"][1];
    let context = cx.new(|cx| ThreadContext::new(&crate::shell::route::Route::parse("/new"), cx));
    let owner = cx.new(|cx| ScriptsRow::new(context, cx));
    let id = Some(text(script, "id").to_owned());
    let draft = Draft::of(script, Some("mod+shift+d".to_owned()));
    cx.new(|cx| Editor::new(owner, id, draft, window, cx))
        .into()
}

/// One action as the project's settings list it.
pub(crate) struct Listed {
    pub id: String,
    pub name: String,
    pub command: String,
    pub shortcut: Option<String>,
}

/// The actions of one project, for its settings page: the page of a new thread in it reads the
/// same list.
pub(crate) fn for_project(project_id: &str, cx: &mut App) -> Entity<ScriptsRow> {
    let route = crate::shell::route::Route::parse(&format!("/new?project={project_id}"));
    cx.new(|cx| {
        let context = cx.new(|cx| ThreadContext::new(&route, cx));
        ScriptsRow::new(context, cx)
    })
}

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixture.json")).unwrap_or_default()
}

pub(crate) struct ScriptsRow {
    context: Entity<ThreadContext>,
    place: Place,
    scripts: Vec<Value>,
    from_file: Vec<Value>,
    /// Those of [`Self::from_file`] that the project does not have.
    offered: Vec<Value>,
    read_from: Option<String>,
    /// The row offers the scripts of `t3.json`; the shortcuts have no use for them.
    reads_file: bool,
    _keys: Option<Subscription>,
    _context: Subscription,
}

/// Runs the project's actions on their shortcuts, as long as the page holds what it returns.
pub(super) fn keys(context: &Entity<ThreadContext>, cx: &mut App) -> Entity<ScriptsRow> {
    let context = context.clone();
    cx.new(|cx| {
        let mut row = ScriptsRow::read_only(context, cx);
        row._keys = Some(cx.observe_keystrokes(|this, event, window, cx| {
            if event.action.is_none() {
                let held = event.context_stack.iter();
                let in_terminal = { held }.any(|context| context.contains("Terminal"));
                this.shortcut(&event.keystroke, in_terminal, window, cx);
            }
        }));
        row
    })
}

impl ScriptsRow {
    fn new(context: Entity<ThreadContext>, cx: &mut Context<Self>) -> Self {
        let mut this = Self::read_only(context, cx);
        this.reads_file = true;
        this.follow(cx);
        this
    }

    /// The project's own scripts, without asking the server for those of its file.
    fn read_only(context: Entity<ThreadContext>, cx: &mut Context<Self>) -> Self {
        let changed = cx.observe(&context, |this, _, cx| this.follow(cx));
        let mut this = Self {
            context,
            place: Place::default(),
            scripts: Vec::new(),
            from_file: Vec::new(),
            offered: Vec::new(),
            read_from: None,
            reads_file: false,
            _keys: None,
            _context: changed,
        };
        this.follow(cx);
        this
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        self.place = Place::read(self.context.read(cx), cx);
        let config = Live::get(cx).and_then(Live::server_config);
        let (Some(project), Some(config)) = (&self.place.project, config) else {
            return;
        };
        let own = scripts_of(project);
        self.scripts = resolve_project_scripts(&config["settings"], project.id(), &own);
        self.offered = rules::importable(&self.scripts, &self.from_file);
        if self.reads_file {
            self.read_file(cx);
        }
        cx.notify();
    }

    fn read_file(&mut self, cx: &mut Context<Self>) {
        let cwd = self.place.cwd().map(str::to_owned);
        if cwd == self.read_from {
            return;
        }
        self.read_from = cwd.clone();
        self.from_file = Vec::new();
        self.offered = Vec::new();
        let Some(cwd) = cwd else {
            return;
        };
        let request = json!({ "cwd": cwd, "relativePath": PROJECT_FILE, "allowMissing": true });
        live::call(
            cx,
            "projects.readFile",
            request,
            move |this: &mut Self, answer, cx| {
                // Most projects have no such file, and one that cannot be read offers nothing.
                let Ok(file) = answer else {
                    return;
                };
                if this.read_from.as_ref() != Some(&cwd) || rules::flag(&file, "truncated") {
                    return;
                }
                let file = parse_t3_project_file(text(&file, "contents"));
                let scripts = file.and_then(|file| file.get("scripts")?.as_array().cloned());
                this.from_file = scripts.unwrap_or_default();
                this.offered = rules::importable(&this.scripts, &this.from_file);
                cx.notify();
            },
        );
    }

    pub(crate) fn listed(&self, cx: &App) -> Vec<Listed> {
        let listed = |script: &Value| Listed {
            id: text(script, "id").to_owned(),
            name: text(script, "name").to_owned(),
            command: text(script, "command").to_owned(),
            shortcut: self
                .keybinding(script, cx)
                .map(|keys| rules::shortcut_label(&keys)),
        };
        self.scripts.iter().map(listed).collect()
    }

    /// The names of the actions that `t3.json` has and the project does not.
    pub(crate) fn offered_names(&self) -> Vec<String> {
        let names = self.offered.iter().map(|script| text(script, "name"));
        names.map(str::to_owned).collect()
    }

    pub(crate) fn import_offered(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let offered = self
            .offered
            .iter()
            .find(|script| text(script, "name") == name);
        if let Some(offered) = offered.cloned() {
            self.import(&offered, window, cx);
        }
    }

    /// Opens the dialog for one action, or for a new one.
    pub(crate) fn open_editor(
        &mut self,
        id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let script = id.and_then(|id| self.scripts.iter().find(|script| script["id"] == id));
        let script = script.cloned();
        self.edit(script.as_ref(), window, cx);
    }

    fn keybinding(&self, script: &Value, cx: &App) -> Option<String> {
        let config = Live::get(cx).and_then(Live::server_config)?;
        rules::keybinding(
            &config["keybindings"],
            &rules::run_command(text(script, "id")),
        )
    }

    fn can_run(&self, cx: &App) -> bool {
        self.context.read(cx).work_id().is_some()
            && self.place.cwd().is_some()
            && holds(cx, TERMINAL_OPERATE)
    }

    fn shortcut(
        &mut self,
        keystroke: &Keystroke,
        in_terminal: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let held = keystroke.modifiers;
        let modifiers = ModifierState {
            control: held.control,
            alt: held.alt,
            shift: held.shift,
            platform: held.platform,
        };
        let context = ShortcutContext {
            terminal_focus: in_terminal,
            ..ShortcutContext::default()
        };
        let keymap = shortcuts::keymap(cx);
        let is_mac = cfg!(target_os = "macos");
        let command = keymap.command_for(&keystroke.key, modifiers, context, is_mac);
        let script = command.and_then(|command| {
            let mut scripts = self.scripts.iter();
            scripts.find(|script| rules::run_command(text(script, "id")) == command)
        });
        if let Some(script) = script.cloned() {
            self.run(&script, window, cx);
        }
    }

    /// Runs a script in an idle terminal or a new one, and shows it.
    fn run(&mut self, script: &Value, window: &mut Window, cx: &mut Context<Self>) {
        let thread_id = self.context.read(cx).work_id().map(str::to_owned);
        let (Some(thread_id), Some(cwd), Some(root)) =
            (thread_id, self.place.cwd(), self.place.project_root())
        else {
            return;
        };
        if !self.can_run(cx) {
            return;
        }
        let stops = rules::flag(script, "stopOnSettle");
        let tabs = super::terminal::shared(&self.context, cx);
        let (terminal_id, reused) = tabs.update(cx, |tabs, _| tabs.claim(stops));
        let worktree = self.place.worktree_path.as_deref();
        let env: Map<String, Value> = project_script_runtime_env(root, worktree, None)
            .into_iter()
            .map(|(name, value)| (name, Value::String(value)))
            .collect();
        let mut open = json!({
            "threadId": thread_id,
            "terminalId": terminal_id,
            "cwd": cwd,
            "env": env,
            "stopOnSettle": stops,
        });
        // A shell that is there keeps its size.
        if !reused {
            open["cols"] = json!(120);
            open["rows"] = json!(30);
        }
        if let Some(worktree) = worktree {
            open["worktreePath"] = json!(worktree);
        }
        let write = json!({
            "threadId": thread_id,
            "terminalId": terminal_id,
            "data": project_script_terminal_input(text(script, "command")),
        });
        if let Some(project) = &self.place.project {
            let held = &super::panel::details::items::preferences(cx)[LAST_SCRIPTS];
            let mut last = held.as_object().cloned().unwrap_or_default();
            last.insert(project.id().to_owned(), script["id"].clone());
            // Forgetting which script was last is no reason to not run it.
            let _ = live::save_preferences(cx, &[(LAST_SCRIPTS, Value::Object(last))]);
        }
        let handle = window.window_handle();
        let preview = script["previewUrl"]
            .as_str()
            .filter(|_| rules::flag(script, "autoOpenPreview"))
            .map(|url| open_payload(&thread_id, url, cx));
        let failed = strings::RUN_FAILED.replace("{name}", text(script, "name"));
        live::run(
            cx,
            move |data| async move {
                data.call(None, "terminal.open", open).await?;
                data.call(None, "terminal.write", write).await
            },
            move |this: &mut Self, answer, cx| {
                let started = answer.is_ok();
                tabs.update(cx, |tabs, cx| tabs.settle(terminal_id, started, cx));
                if let Err(error) = answer {
                    notify_failure(handle, failed, &error, cx);
                    return;
                }
                this.context.update(cx, |_, cx| {
                    cx.emit(ThreadEvent::OpenPanel(PanelTab::Terminal));
                });
                let Some(preview) = preview else {
                    return;
                };
                let thread = preview["threadId"].as_str().unwrap_or_default().to_owned();
                live::call(
                    cx,
                    "preview.open",
                    preview,
                    move |_: &mut Self, answer, cx| match answer {
                        Ok(page) => show_page(thread, page, cx),
                        Err(error) => notify_failure(handle, strings::PREVIEW_FAILED, &error, cx),
                    },
                );
            },
        );
    }

    /// Saves `scripts` and the shortcut of `id`, then tells `done`.
    fn save(
        &self,
        scripts: &[Value],
        id: &str,
        keybinding: Option<&str>,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, Result<(), DataError>, &mut Context<Self>) + 'static,
    ) {
        let live = Live::get(cx);
        let config = live.and_then(Live::server_config);
        let (Some(project), Some(config)) = (&self.place.project, config) else {
            done_later(cx, done);
            return;
        };
        let shell = live.and_then(Live::shell);
        let snapshot = shell.as_ref().and_then(|shell| shell.snapshot.as_ref());
        let projects: Vec<(String, Vec<Value>)> = snapshot
            .into_iter()
            .flat_map(|snapshot| snapshot.projects.iter())
            .map(|project| (project.id().to_owned(), scripts_of(project)))
            .collect();
        let requests = Save {
            config: &config,
            project_id: project.id(),
            projects: &projects,
            scripts,
            id,
            keybinding,
        }
        .requests();
        live::run(
            cx,
            move |data| async move {
                for (method, request) in requests {
                    data.call(None, method, request).await?;
                }
                Ok(())
            },
            done,
        );
    }

    /// Adds a script, or changes the one named `id`.
    pub(super) fn submit(
        &self,
        id: Option<&str>,
        draft: &Draft,
        keybinding: Option<&str>,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, Result<(), DataError>, &mut Context<Self>) + 'static,
    ) {
        let id = id.map_or_else(|| rules::next_id(&draft.name, &self.scripts), str::to_owned);
        let next = rules::with_script(&self.scripts, &id, draft);
        self.save(&next, &id, keybinding, cx, done);
    }

    pub(super) fn delete(&self, id: &str, window: AnyWindowHandle, cx: &mut Context<Self>) {
        let deleted = self.scripts.iter().find(|script| script["id"] == id);
        let name = deleted.map(|script| text(script, "name").to_owned());
        let name = name.unwrap_or_default();
        let kept = self.scripts.iter().filter(|script| script["id"] != id);
        let kept: Vec<Value> = kept.cloned().collect();
        let may_unbind = holds(cx, crate::data::SETTINGS_WRITE);
        self.save(
            &kept,
            id,
            may_unbind.then_some(""),
            cx,
            move |_, answer, cx| match answer {
                Ok(()) => {
                    let title = strings::DELETED.replace("{name}", &name);
                    notify(window, Notification::success(title), cx);
                }
                Err(error) => notify_failure(window, strings::DELETE_FAILED, &error, cx),
            },
        );
    }

    fn import(&self, offered: &Value, window: &mut Window, cx: &mut Context<Self>) {
        let draft = Draft::of(offered, None);
        let failed = strings::IMPORT_FAILED.replace("{name}", &draft.name);
        let handle = window.window_handle();
        self.submit(None, &draft, None, cx, move |_, answer, cx| {
            if let Err(error) = answer {
                notify_failure(handle, failed, &error, cx);
            }
        });
    }

    fn edit(&self, script: Option<&Value>, window: &mut Window, cx: &mut Context<Self>) {
        let id = script.map(|script| text(script, "id").to_owned());
        let keybinding = script.and_then(|script| self.keybinding(script, cx));
        let draft = Draft::of(script.unwrap_or(&Value::Null), keybinding);
        Editor::open(cx.entity(), id, draft, window, cx);
    }

    fn menu(view: &Entity<Self>, menu: PopupMenu, cx: &App) -> PopupMenu {
        let this = view.read(cx);
        let can_run = this.can_run(cx);
        let mut menu = menu;
        for (index, script) in this.scripts.iter().enumerate() {
            let label = rules::menu_label(script);
            let shortcut = this.keybinding(script, cx);
            let shortcut = shortcut.map(|it| rules::shortcut_label(&it));
            let name = strings::EDIT.replace("{name}", text(script, "name"));
            let (runs, edits) = (
                (view.clone(), script.clone()),
                (view.clone(), script.clone()),
            );
            menu = menu.item(
                PopupMenuItem::element(move |_, cx| {
                    let muted = Theme::installed(cx).colors.muted_foreground;
                    let (view, script) = edits.clone();
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                        .children(
                            shortcut
                                .clone()
                                .map(|text| div().text_xs().text_color(muted).child(text)),
                        )
                        .child(
                            IconButton::new(format!("script-edit-{index}"), IconName::Settings)
                                .label(name.clone())
                                .variant(ButtonVariant::GhostMuted)
                                .size(ButtonSize::IconXs)
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    view.update(cx, |this, cx| {
                                        this.edit(Some(&script), window, cx);
                                    });
                                }),
                        )
                })
                .icon(Icon::new(rules::icon(script)))
                .disabled(!can_run)
                .on_click(move |_, window, cx| {
                    let (view, script) = &runs;
                    view.update(cx, |this, cx| this.run(script, window, cx));
                }),
            );
        }
        let can_edit = holds(cx, ORCHESTRATION_OPERATE);
        if !this.offered.is_empty() {
            menu = menu
                .when(!this.scripts.is_empty(), PopupMenu::separator)
                .label(strings::FROM_FILE);
        }
        for offered in &this.offered {
            let (view, script) = (view.clone(), offered.clone());
            let (name, command) = (
                rules::menu_label(offered),
                text(offered, "command").to_owned(),
            );
            menu = menu.item(
                PopupMenuItem::element(move |_, cx| {
                    let theme = Theme::installed(cx);
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .child(div().flex_shrink_0().child(name.clone()))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_family(theme.typography.code_font_family.clone())
                                .text_color(theme.colors.muted_foreground)
                                .child(command.clone()),
                        )
                        .child(Icon::new(IconName::Download).size(px(14.)))
                })
                .icon(Icon::new(rules::icon(offered)))
                .disabled(!can_edit)
                .on_click(move |_, window, cx| {
                    view.update(cx, |this, cx| this.import(&script, window, cx));
                }),
            );
        }
        let view = view.clone();
        menu.item(
            PopupMenuItem::new(strings::ADD_SCRIPT)
                .icon(Icon::new(IconName::Plus))
                .on_click(move |_, window, cx| {
                    view.update(cx, |this, cx| this.edit(None, window, cx));
                }),
        )
    }
}

/// The scripts stored on the project itself.
fn scripts_of(project: &ortres_client::store::Row) -> Vec<Value> {
    let scripts = project.get("scripts").and_then(Value::as_array);
    scripts.cloned().unwrap_or_default()
}

/// Without a server there is nothing to save to.
fn done_later<V: 'static>(
    cx: &mut Context<V>,
    done: impl FnOnce(&mut V, Result<(), DataError>, &mut Context<V>) + 'static,
) {
    cx.spawn(async move |this, cx| {
        let _ = this.update(cx, |this, cx| {
            done(this, Err(DataError::NoActiveEnvironment), cx);
        });
    })
    .detach();
}

impl Render for ScriptsRow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        if self.scripts.is_empty() && self.offered.is_empty() {
            let icon = row::icon(IconName::Plus, &theme);
            let content = row::content(icon, strings::ADD_SCRIPT, &theme);
            return row::button("script-add", strings::ADD_SCRIPT, content)
                .on_click(cx.listener(|this, _, window, cx| this.edit(None, window, cx)))
                .into_any_element();
        }
        let project = self.place.project.as_ref().map(|project| project.id());
        let held = super::panel::details::items::preferences(cx);
        let last = project.and_then(|id| held[LAST_SCRIPTS][id].as_str());
        let primary = rules::primary(&self.scripts, last).cloned();
        let view = cx.entity();
        let open_menu = move |menu: PopupMenu, _: &mut Window, cx: &mut Context<PopupMenu>| {
            Self::menu(&view, menu, cx)
        };
        let group = h_flex().id("scripts").role(Role::Group).w_full();
        let Some(script) = primary else {
            // Scripts to take over, or that only run by themselves: the row opens the menu.
            let icon = row::icon(IconName::Wrench, &theme);
            let content = row::content(icon, strings::ACTIONS, &theme).child(
                Icon::new(IconName::ChevronDown)
                    .size(px(14.))
                    .text_color(theme.colors.muted_foreground),
            );
            return group
                .aria_label(strings::PROJECT_ACTIONS)
                .child(
                    row::button("scripts-menu", strings::CHOOSE_ACTION, content)
                        .dropdown_menu(open_menu),
                )
                .into_any_element();
        };
        let run = strings::RUN.replace("{name}", text(&script, "name"));
        let can_run = self.can_run(cx);
        let content = row::content(
            row::icon(rules::icon(&script), &theme),
            text(&script, "name").to_owned(),
            &theme,
        );
        let hint = if holds(cx, TERMINAL_OPERATE) || Live::get(cx).is_none() {
            run.clone()
        } else {
            strings::NEEDS_TERMINAL.to_owned()
        };
        group
            .aria_label(strings::SCRIPTS)
            .child(
                div().flex_1().min_w_0().child(
                    row::button("script-run", run, content)
                        .tooltip(hint)
                        .disabled(!can_run)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.run(&script, window, cx);
                        })),
                ),
            )
            .child(
                row::more("scripts-more", strings::SCRIPT_ACTIONS, &theme).dropdown_menu(open_menu),
            )
            .into_any_element()
    }
}
