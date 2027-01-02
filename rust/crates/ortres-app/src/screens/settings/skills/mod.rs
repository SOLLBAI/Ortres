//! Settings → Skills & MCP (S22): `AgentAssetsSettings.tsx`.

mod rules;
mod strings;
#[cfg(test)]
mod tests;

use std::collections::HashSet;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::connected::{Notice, ServerState, flag, holds_scope, list, ready_config, text};
use crate::data::{DataError, LOCAL_ENVIRONMENT, ORCHESTRATION_OPERATE};
use crate::live::{self, Live};
use crate::theme::Theme;
use crate::ui::input::{input_state, textarea_state};
use crate::ui::{
    AlertDialog, Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, Choice, Dialog,
    IconButton, InputField, InputSize, SettingsPageContainer, SettingsSection, Spinner,
    SpinnerSize, SpinnerTone, Switch, TextareaField,
};

use strings as copy;

enum Scan {
    Waiting,
    Scanning,
    Done(Value),
    Failed(String),
}

struct McpForm {
    editing: Option<String>,
    name: Entity<InputState>,
    command: Entity<InputState>,
    url: Entity<InputState>,
    args: Entity<TextareaState>,
    env: Entity<TextareaState>,
    headers: Entity<TextareaState>,
    project: Entity<InputState>,
    transport: &'static str,
    scope: &'static str,
}

pub struct SkillsScreen {
    /// Drawn inside another page (Marketplace → Installed), which scrolls it.
    embedded: bool,
    is_recorded: bool,
    scan: Scan,
    marketplace: Value,
    /// The project folders the scan looked into, as the server takes them.
    roots: Value,
    /// The skill folder or server name that a call is changing.
    busy: Option<String>,
    folded: HashSet<&'static str>,
    /// The server of a harness that the user is asked about.
    asked: Option<Value>,
    editor: Option<McpForm>,
    notice: Option<Notice>,
    _live: Subscription,
}

fn project_roots(cx: &App) -> Value {
    let shell = Live::get(cx)
        .and_then(Live::data)
        .and_then(|data| data.shell(Some(LOCAL_ENVIRONMENT)).ok());
    let snapshot = shell.as_ref().and_then(|shell| shell.snapshot.as_ref());
    let projects = snapshot.map_or(&[][..], |snapshot| snapshot.projects.as_slice());
    projects
        .iter()
        .filter(|project| flag(project.value(), "isScratch") != Some(true))
        .filter_map(|project| {
            let path = project.str("workspaceRoot")?;
            Some(json!({ "path": path, "title": project.str("title").unwrap_or(path) }))
        })
        .collect()
}

impl SkillsScreen {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            embedded: false,
            is_recorded: false,
            scan: Scan::Waiting,
            marketplace: Value::Null,
            roots: Value::Null,
            busy: None,
            folded: HashSet::from(["projects"]),
            asked: None,
            editor: None,
            notice: None,
            _live: cx.observe_global::<Live>(|this, cx| {
                this.sync(cx);
                cx.notify();
            }),
        };
        this.sync(cx);
        this
    }

    pub fn recorded(cx: &mut Context<Self>) -> Self {
        let mut recorded: Value =
            serde_json::from_str(include_str!("fixture.json")).unwrap_or_default();
        Self {
            is_recorded: true,
            marketplace: recorded["marketplace"].take(),
            scan: Scan::Done(recorded["library"].take()),
            ..Self::new(cx)
        }
    }

    pub fn embedded(mut self) -> Self {
        self.embedded = true;
        self
    }

    /// Scans again after the marketplace installed or removed something.
    pub fn rescan(&mut self, cx: &mut Context<Self>) {
        if !self.is_recorded && !matches!(self.scan, Scan::Waiting) {
            self.load(cx);
        }
    }

    /// Scans after connecting and when the set of project folders changes.
    fn sync(&mut self, cx: &mut Context<Self>) {
        if self.is_recorded {
            return;
        }
        if ready_config(cx).is_none() {
            self.scan = Scan::Waiting;
            return;
        }
        let roots = project_roots(cx);
        if matches!(self.scan, Scan::Waiting) || roots != self.roots {
            self.roots = roots;
            self.load(cx);
        }
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.scan = Scan::Scanning;
        let input = json!({ "projectRoots": self.roots });
        let asked = self.roots.clone();
        live::call(
            cx,
            "server.listAgentAssets",
            input,
            move |this: &mut Self, result, cx| {
                if this.roots != asked {
                    return;
                }
                this.scan = match result {
                    Ok(result) => Scan::Done(result),
                    Err(error) => {
                        Scan::Failed(rules::failure(&error.to_string(), copy::THE_SCAN_FAILED))
                    }
                };
                cx.notify();
            },
        );
        live::call(
            cx,
            "marketplace.list",
            json!({}),
            |this: &mut Self, result, cx| {
                this.marketplace = result.unwrap_or_default();
                cx.notify();
            },
        );
    }

    /// Changes one skill or server; `done` gets the server's answer.
    fn change(
        &mut self,
        busy: String,
        method: &'static str,
        input: Value,
        failed: (&'static str, &'static str),
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, Value, &mut Context<Self>) + 'static,
    ) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some(busy);
        live::call(
            cx,
            method,
            input,
            move |this: &mut Self, result: Result<Value, DataError>, cx| {
                this.busy = None;
                match result {
                    Ok(answer) => done(this, answer, cx),
                    Err(error) => {
                        let detail = rules::failure(&error.to_string(), failed.1);
                        this.notice = Some(Notice::error(failed.0, detail));
                    }
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn add(&mut self, directory: String, cx: &mut Context<Self>) {
        let input = json!({ "directory": directory, "projectRoots": self.roots });
        let failed = (copy::COULD_NOT_IMPORT_SKILL, copy::THE_IMPORT_FAILED);
        self.change(
            directory,
            "server.installAgentSkill",
            input,
            failed,
            cx,
            |this, result, _| this.scan = Scan::Done(result),
        );
    }

    fn update(&mut self, skill: &Value, item: String, cx: &mut Context<Self>) {
        let name = word(skill, "name").to_owned();
        let failed = (copy::COULD_NOT_UPDATE_SKILL, copy::THE_UPDATE_FAILED);
        self.change(
            word(skill, "directory").to_owned(),
            "marketplace.update",
            json!({ "itemId": item }),
            failed,
            cx,
            move |this, _, cx| {
                this.notice = Some(Notice::success(copy::updated_name(&name), ""));
                this.load(cx);
            },
        );
    }

    fn remove_skill(&mut self, skill: &Value, cx: &mut Context<Self>) {
        let name = word(skill, "name").to_owned();
        let failed = (copy::COULD_NOT_REMOVE_SKILL, copy::THE_REMOVAL_FAILED);
        self.change(
            word(skill, "directory").to_owned(),
            "server.removeAgentSkill",
            json!({ "slug": skill["slug"], "projectRoots": self.roots }),
            failed,
            cx,
            move |this, result, _| {
                this.scan = Scan::Done(result);
                this.notice = Some(Notice::success(copy::removed_name(&name), ""));
            },
        );
    }

    /// Asks first when the server is in a harness's own file.
    fn ask_remove_server(&mut self, server: &Value, cx: &mut Context<Self>) {
        if rules::is_shared_server(server) {
            self.remove_server(server, cx);
        } else {
            self.asked = Some(server.clone());
            cx.notify();
        }
    }

    fn remove_server(&mut self, server: &Value, cx: &mut Context<Self>) {
        let name = word(server, "name").to_owned();
        let failed = (copy::COULD_NOT_REMOVE_MCP, copy::THE_REMOVAL_FAILED);
        self.change(
            server_id(server),
            "server.removeAgentMcpServer",
            rules::server_input(server, &self.roots),
            failed,
            cx,
            move |this, result, _| {
                this.scan = Scan::Done(result);
                this.notice = Some(Notice::success(copy::removed_name(&name), ""));
            },
        );
    }

    fn enable_server(&mut self, server: &Value, enabled: bool, cx: &mut Context<Self>) {
        let mut input = rules::server_input(server, &self.roots);
        input["enabled"] = json!(enabled);
        let failed = (copy::COULD_NOT_UPDATE_MCP, copy::THE_UPDATE_FAILED);
        self.change(
            server_id(server),
            "server.setAgentMcpServerEnabled",
            input,
            failed,
            cx,
            |this, result, _| this.scan = Scan::Done(result),
        );
    }

    fn open_editor(&mut self, server: Option<&Value>, window: &mut Window, cx: &mut Context<Self>) {
        let (name, command, url, project_path, transport, scope) = match server {
            Some(server) => {
                let origin = text(server, "origin");
                let project = (origin == Some("project"))
                    .then(|| {
                        let path = word(server, "path");
                        path.strip_suffix("/.mcp.json")
                            .or_else(|| path.strip_suffix("\\.mcp.json"))
                            .unwrap_or(path)
                            .to_owned()
                    })
                    .unwrap_or_default();
                (
                    word(server, "name").to_owned(),
                    word(server, "command").to_owned(),
                    word(server, "url").to_owned(),
                    project,
                    if text(server, "url").is_some() {
                        "http"
                    } else {
                        "stdio"
                    },
                    if origin == Some("project") {
                        "project"
                    } else {
                        "environment"
                    },
                )
            }
            None => (
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                "stdio",
                "environment",
            ),
        };
        let name_input = input_state(window, cx, copy::NAME);
        let _ = name_input.update(cx, |state, cx| state.set_value(name, window, cx));
        let command_input = input_state(window, cx, copy::COMMAND);
        let _ = command_input.update(cx, |state, cx| state.set_value(command, window, cx));
        let url_input = input_state(window, cx, copy::URL);
        let _ = url_input.update(cx, |state, cx| state.set_value(url, window, cx));
        let project_input = input_state(window, cx, copy::PROJECT_FOLDER);
        let _ = project_input.update(cx, |state, cx| state.set_value(project_path, window, cx));
        self.editor = Some(McpForm {
            editing: server.map(|server| word(server, "name").to_owned()),
            name: name_input,
            command: command_input,
            url: url_input,
            args: textarea_state(window, cx, copy::ARGUMENTS),
            env: textarea_state(window, cx, copy::ENVIRONMENT),
            headers: textarea_state(window, cx, copy::HEADERS),
            project: project_input,
            transport,
            scope,
        });
        cx.notify();
    }

    fn save_editor(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.editor else {
            return;
        };
        let name = form.name.read(cx).value().trim().to_owned();
        let project = form.project.read(cx).value().trim().to_owned();
        let (command, url, args, env, headers) = (
            form.command.read(cx).value().to_string(),
            form.url.read(cx).value().to_string(),
            form.args.read(cx).value().to_string(),
            form.env.read(cx).value().to_string(),
            form.headers.read(cx).value().to_string(),
        );
        let definition =
            rules::transport_input(form.transport, &command, &url, &args, &env, &headers);
        let Some(definition) = definition else {
            return;
        };
        if name.is_empty() || (form.scope == "project" && project.is_empty()) {
            return;
        }
        let mut input = json!({
            "name": name,
            "transport": definition,
            "enabled": true,
            "projectRoots": self.roots,
        });
        if form.scope == "project" {
            input["scope"] = json!("project");
            input["projectPath"] = json!(project);
        } else {
            input["scope"] = json!("environment");
        }
        let failed = (copy::COULD_NOT_SAVE_MCP, copy::THE_UPDATE_FAILED);
        self.change(
            format!("form:{name}"),
            "server.upsertAgentMcpServer",
            input,
            failed,
            cx,
            move |this, result, _| {
                this.scan = Scan::Done(result);
                this.editor = None;
                this.notice = Some(Notice::success(copy::saved_name(&name), ""));
            },
        );
    }

    fn import_servers(&mut self, cx: &mut Context<Self>) {
        let failed = (copy::COULD_NOT_IMPORT_MCP, copy::THE_IMPORT_FAILED);
        self.change(
            "import-servers".to_owned(),
            "server.importAgentMcpServers",
            json!({ "projectRoots": self.roots }),
            failed,
            cx,
            |this, result, _| {
                this.scan = Scan::Done(result);
                this.notice = Some(Notice::success(copy::IMPORT_SERVERS, ""));
            },
        );
    }

    fn editor_dialog(&self, cx: &mut Context<Self>) -> Option<Dialog> {
        let form = self.editor.as_ref()?;
        let label = |text: &'static str| div().text_xs().child(text);
        let field =
            |id: &'static str, text: &'static str, input: Entity<InputState>, disabled: bool| {
                div().flex().flex_col().gap_1p5().child(label(text)).child(
                    InputField::new(id, input)
                        .size(InputSize::Sm)
                        .disabled(disabled)
                        .aria_label(text),
                )
            };
        let area = |id: &'static str, text: &'static str, input: Entity<TextareaState>| {
            div().flex().flex_col().gap_1p5().child(label(text)).child(
                TextareaField::new(id, input)
                    .height(px(70.))
                    .aria_label(text),
            )
        };
        let scope_choice = Choice::new("mcp-scope", form.scope)
            .options([
                ("environment", copy::ENVIRONMENT_SCOPE),
                ("project", copy::PROJECT_SCOPE),
            ])
            .on_pick(cx.listener(|this, value: &SharedString, _, cx| {
                if let Some(form) = this.editor.as_mut() {
                    form.scope = if value.as_ref() == "project" {
                        "project"
                    } else {
                        "environment"
                    };
                }
                cx.notify();
            }));
        let transport_choice = Choice::new("mcp-transport", form.transport)
            .options([
                ("stdio", copy::STDIO_TRANSPORT),
                ("http", copy::HTTP_TRANSPORT),
            ])
            .on_pick(cx.listener(|this, value: &SharedString, _, cx| {
                if let Some(form) = this.editor.as_mut() {
                    form.transport = if value.as_ref() == "http" {
                        "http"
                    } else {
                        "stdio"
                    };
                }
                cx.notify();
            }));
        let mut body = div().px_6().pb_3().flex().flex_col().gap_4();
        body = body
            .child(field(
                "mcp-name",
                copy::NAME,
                form.name.clone(),
                form.editing.is_some(),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(label(copy::SCOPE))
                    .child(scope_choice),
            );
        if form.scope == "project" {
            body = body.child(field(
                "mcp-project",
                copy::PROJECT_FOLDER,
                form.project.clone(),
                false,
            ));
        }
        body = body.child(
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(label(copy::TRANSPORT))
                .child(transport_choice),
        );
        if form.transport == "http" {
            body = body
                .child(field("mcp-url", copy::URL, form.url.clone(), false))
                .child(area("mcp-headers", copy::HEADERS, form.headers.clone()));
        } else {
            body = body
                .child(field(
                    "mcp-command",
                    copy::COMMAND,
                    form.command.clone(),
                    false,
                ))
                .child(area("mcp-args", copy::ARGUMENTS, form.args.clone()))
                .child(area("mcp-env", copy::ENVIRONMENT, form.env.clone()));
        }
        let busy = self.busy.is_some();
        let cancel = Button::new("mcp-cancel")
            .label(copy::CANCEL)
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Sm)
            .disabled(busy)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.editor = None;
                cx.notify();
            }));
        let save = Button::new("mcp-save")
            .label(copy::SAVE)
            .size(ButtonSize::Sm)
            .disabled(busy)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.save_editor(cx)));
        let close = cx.listener(|this, open: &bool, _, cx| {
            if !*open {
                this.editor = None;
                cx.notify();
            }
        });
        Some(
            Dialog::new("mcp-editor")
                .open(true)
                .title(if form.editing.is_some() {
                    copy::EDIT_SERVER_TITLE
                } else {
                    copy::NEW_SERVER_TITLE
                })
                .on_open_change(move |open, window, cx| close(&open, window, cx))
                .child(body)
                .footer(div().flex().justify_end().gap_2().child(cancel).child(save)),
        )
    }

    fn question(&self, cx: &mut Context<Self>) -> Option<AlertDialog> {
        let server = self.asked.as_ref()?;
        let screen = cx.weak_entity();
        Some(
            AlertDialog::new("mcp-remove")
                .open(true)
                .title(copy::remove_question(
                    word(server, "name"),
                    word(server, "source"),
                ))
                .description(copy::remove_note(word(server, "path")))
                .cancel_label(copy::CANCEL)
                .confirm_label(copy::REMOVE)
                .destructive(true)
                .on_open_change(move |is_open, _, cx| {
                    let _ = screen.update(cx, |this, cx| {
                        if !is_open {
                            this.asked = None;
                            cx.notify();
                        }
                    });
                })
                .on_confirm(cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some(server) = this.asked.take() {
                        this.remove_server(&server, cx);
                    }
                })),
        )
    }

    fn section(
        &self,
        id: &'static str,
        title: &'static str,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let is_open = !self.folded.contains(id);
        let toggle = IconButton::new(
            format!("fold-{id}"),
            if is_open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            },
        )
        .label(title)
        .variant(ButtonVariant::GhostMuted)
        .size(ButtonSize::IconXs)
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            if !this.folded.remove(id) {
                this.folded.insert(id);
            }
            cx.notify();
        }));
        SettingsSection::new(id, title)
            .collapsible(true)
            .open(is_open)
            .header_action(toggle)
    }

    fn skill_row(
        &self,
        result: &Value,
        skill: &Value,
        can_change: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let (name, slug) = (word(skill, "name"), word(skill, "slug"));
        let directory = word(skill, "directory").to_owned();
        let is_busy = self.busy.as_ref() == Some(&directory);
        let is_shared = rules::is_shared_skill(skill);
        let title = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_2()
            .child(name_line(name))
            .when(slug != name, |title| {
                title.child(code(slug, theme).text_color(theme.colors.muted_foreground))
            })
            .child(origin_badge(&directory, is_shared, word(skill, "source")));
        let about = text(skill, "description").map(|about| {
            div()
                .line_clamp(2)
                .text_ellipsis()
                .text_xs()
                .text_color(theme.colors.muted_foreground)
                .child(about.to_owned())
        });
        let mut actions = div().flex().flex_none().items_center().gap_1();
        if can_change && is_shared {
            if let Some(item) = rules::update_item(&self.marketplace, skill) {
                let (item, skill) = (item.to_owned(), skill.clone());
                actions = actions.child(
                    Button::new(format!("update-{directory}"))
                        .label(copy::UPDATE)
                        .icon(IconName::RefreshCw)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Xs)
                        .disabled(is_busy)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.update(&skill, item.clone(), cx);
                        })),
                );
            }
            let skill = skill.clone();
            actions = actions.child(remove_button(&directory, name).disabled(is_busy).on_click(
                cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.remove_skill(&skill, cx);
                }),
            ));
        } else if can_change && rules::can_add(result, skill) {
            let folder = directory.clone();
            actions = actions.child(
                Button::new(format!("add-{directory}"))
                    .label(copy::ADD_TO_LIBRARY)
                    .icon(IconName::FolderPlus)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Xs)
                    .disabled(self.busy.is_some())
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.add(folder.clone(), cx);
                    })),
            );
        }
        asset_row(IconName::Puzzle, theme)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(title)
                    .children(about)
                    .child(path_line(&directory, theme)),
            )
            .children(is_busy.then(|| spinner("busy-skill")))
            .child(actions)
    }

    fn server_row(
        &self,
        server: &Value,
        can_change: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let (name, path) = (word(server, "name").to_owned(), word(server, "path"));
        let id = server_id(server);
        let is_busy = self.busy.as_ref() == Some(&id);
        let is_shared = rules::is_shared_server(server);
        let is_disabled = flag(server, "disabled") == Some(true);
        let title = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_2()
            .child(name_line(&name))
            .child(origin_badge(&id, is_shared, word(server, "source")))
            .children(is_disabled.then(|| {
                Badge::new(format!("disabled-{id}"), copy::DISABLED).variant(BadgeVariant::Outline)
            }));
        let detail = ["url", "command", "transport"]
            .into_iter()
            .find_map(|key| text(server, key));
        let actions =
            (can_change && (rules::can_remove(server) || rules::can_edit(server))).then(|| {
                let (screen, toggled, removed) = (cx.weak_entity(), server.clone(), server.clone());
                let editing = server.clone();
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_1()
                    .children(is_busy.then(|| spinner("busy-server")))
                    .children(rules::can_edit(server).then(|| {
                        Button::new(format!("edit-{id}"))
                            .label(copy::EDIT_SERVER)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Xs)
                            .disabled(is_busy)
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.open_editor(Some(&editing), window, cx);
                            }))
                    }))
                    .children(
                        (rules::can_remove(server) && rules::can_switch(server)).then(|| {
                            Switch::new(format!("enabled-{id}"))
                                .checked(!is_disabled)
                                .disabled(is_busy)
                                .aria_label(if is_disabled {
                                    copy::enable_name(&name)
                                } else {
                                    copy::disable_name(&name)
                                })
                                .on_change(move |enabled, _, cx| {
                                    let _ = screen.update(cx, |this, cx| {
                                        this.enable_server(&toggled, *enabled, cx);
                                    });
                                })
                        }),
                    )
                    .children((rules::can_remove(server) && can_change).then(|| {
                        remove_button(&id, &name)
                            .disabled(is_busy)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.ask_remove_server(&removed, cx);
                            }))
                    }))
            });
        asset_row(IconName::Server, theme)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(title)
                    .children(detail.map(|detail| {
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(theme.colors.muted_foreground)
                            .child(detail.to_owned())
                    }))
                    .child(path_line(path, theme)),
            )
            .children(actions)
    }
}

fn word<'a>(value: &'a Value, key: &str) -> &'a str {
    text(value, key).unwrap_or_default()
}

fn server_id(server: &Value) -> String {
    format!("{}:{}", word(server, "path"), word(server, "name"))
}

fn spinner(id: &'static str) -> Spinner {
    Spinner::new(id)
        .size(SpinnerSize::Sm)
        .tone(SpinnerTone::Muted)
}

fn name_line(name: &str) -> Div {
    div()
        .truncate()
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .child(name.to_owned())
}

fn code(text: &str, theme: &Theme) -> Div {
    div()
        .text_size(px(11.))
        .font_family(theme.typography.code_font_family.clone())
        .child(text.to_owned())
}

fn path_line(path: &str, theme: &Theme) -> Div {
    code(path, theme)
        .truncate()
        .text_color(theme.colors.muted_foreground.opacity(0.6))
}

fn origin_badge(id: &str, is_shared: bool, source: &str) -> Badge {
    let (label, variant) = if is_shared {
        (copy::SHARED_APP_LIBRARY, BadgeVariant::Secondary)
    } else {
        (source, BadgeVariant::Outline)
    };
    Badge::new(format!("origin-{id}"), label.to_owned()).variant(variant)
}

fn remove_button(id: &str, name: &str) -> Button {
    Button::new(format!("remove-{id}"))
        .label(copy::REMOVE)
        .icon(IconName::Trash)
        .variant(ButtonVariant::GhostDestructive)
        .size(ButtonSize::Xs)
        .aria_label(format!("{} {name}", copy::REMOVE))
}

fn asset_row(icon: IconName, theme: &Theme) -> Div {
    div().flex().items_start().gap_3().px_4().py(px(10.)).child(
        div()
            .mt_0p5()
            .size_7()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .bg(theme.colors.muted.opacity(0.6))
            .text_color(theme.colors.muted_foreground)
            .child(gpui_kit::component::Icon::new(icon).size(px(14.))),
    )
}

fn scanning_row(id: &'static str, label: &'static str, theme: &Theme) -> Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .gap_2()
        .px_3()
        .py_6()
        .text_xs()
        .text_color(theme.colors.muted_foreground)
        .child(spinner(id))
        .child(label)
}

fn empty_library(
    icon: IconName,
    title: &'static str,
    hint: &'static str,
    path: &str,
    theme: &Theme,
) -> Div {
    let muted = theme.colors.muted_foreground;
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(6.))
        .px_4()
        .py_8()
        .text_center()
        .child(
            div()
                .size_9()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(theme.colors.muted.opacity(0.6))
                .text_color(muted)
                .child(gpui_kit::component::Icon::new(icon).size_4()),
        )
        .child(name_line(title).mt_1())
        .child(
            div()
                .max_w(px(384.))
                .text_xs()
                .text_color(muted)
                .child(hint),
        )
        .child(
            code(path, theme)
                .mt_1()
                .max_w_full()
                .truncate()
                .rounded(px(6.))
                .bg(theme.colors.muted.opacity(0.5))
                .px_2()
                .py_1()
                .text_color(muted.opacity(0.8)),
        )
}

impl Render for SkillsScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let root = div()
            .when(!self.embedded, |root| {
                root.size_full().bg(theme.colors.background)
            })
            .text_color(theme.colors.foreground);
        if !self.is_recorded
            && let Some(notice) = ServerState::read(cx).notice()
        {
            return root.child(notice);
        }
        let can_change = self.is_recorded || holds_scope(ORCHESTRATION_OPERATE, cx);
        let mut skills = self.section("skills", copy::SKILLS_TITLE, cx);
        let mut servers = self.section("mcp", copy::MCP_TITLE, cx);
        let mut failure = None;
        let mut projects = Vec::new();
        match &self.scan {
            Scan::Waiting | Scan::Scanning => {
                skills = skills.child(scanning_row("skills-wait", copy::LOADING_SKILLS, &theme));
                servers =
                    servers.child(scanning_row("mcp-wait", copy::LOADING_MCP_SERVERS, &theme));
            }
            Scan::Failed(reason) => failure = Some(reason.clone()),
            Scan::Done(result) => {
                let path = word(result, "libraryPath");
                let (of_projects, found): (Vec<_>, Vec<_>) = list(result, "skills")
                    .iter()
                    .partition(|skill| rules::is_of_project(skill));
                for skill in of_projects {
                    // One that the library has is listed there.
                    if rules::can_add(result, skill) {
                        let row = self.skill_row(result, skill, can_change, &theme, cx);
                        projects.push(row);
                    }
                }
                for skill in &found {
                    skills = skills.child(self.skill_row(result, skill, can_change, &theme, cx));
                }
                if found.is_empty() {
                    skills = skills.child(empty_library(
                        IconName::Puzzle,
                        copy::NO_SKILLS_INSTALLED,
                        copy::SKILLS_EMPTY_HINT,
                        path,
                        &theme,
                    ));
                }
                let (of_projects, found): (Vec<_>, Vec<_>) = list(result, "mcpServers")
                    .iter()
                    .partition(|server| rules::is_of_project(server));
                for server in of_projects {
                    projects.push(self.server_row(server, can_change, &theme, cx));
                }
                for server in &found {
                    servers = servers.child(self.server_row(server, can_change, &theme, cx));
                }
                if found.is_empty() {
                    servers = servers.child(empty_library(
                        IconName::Server,
                        copy::NO_MCP_SERVERS_INSTALLED,
                        copy::MCP_EMPTY_HINT,
                        path,
                        &theme,
                    ));
                }
            }
        }
        if can_change && matches!(self.scan, Scan::Done(_)) {
            servers = servers.child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .child(
                        Button::new("mcp-import-servers")
                            .label(copy::IMPORT_SERVERS)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Xs)
                            .disabled(self.busy.is_some())
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.import_servers(cx);
                            })),
                    )
                    .child(
                        Button::new("mcp-add-server")
                            .label(copy::ADD_SERVER)
                            .icon(IconName::Plus)
                            .size(ButtonSize::Xs)
                            .disabled(self.busy.is_some())
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.open_editor(None, window, cx);
                            })),
                    ),
            );
        }
        let mut parts = Vec::new();
        if let Some(notice) = &self.notice {
            parts.push(
                notice
                    .alert(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.notice = None;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        parts.push(skills.into_any_element());
        parts.push(servers.into_any_element());
        if !projects.is_empty() {
            let section = self.section("projects", copy::PROJECTS_TITLE, cx);
            let section = projects.into_iter().fold(section, SettingsSection::child);
            parts.push(section.into_any_element());
        }
        parts.extend(self.question(cx).map(IntoElement::into_any_element));
        if let Some(dialog) = self.editor_dialog(cx) {
            parts.push(dialog.into_any_element());
        }
        if let Some(failure) = failure {
            parts.push(
                div()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(theme.colors.destructive.opacity(0.3))
                    .bg(theme.colors.destructive.opacity(0.05))
                    .px_3()
                    .py_2()
                    .text_xs()
                    .text_color(theme.colors.destructive)
                    .child(failure)
                    .into_any_element(),
            );
        }
        if self.embedded {
            return root.flex().flex_col().gap_8().children(parts);
        }
        root.child(
            div()
                .id("settings-skills")
                .size_full()
                .overflow_y_scroll()
                .child(parts.into_iter().fold(
                    SettingsPageContainer::new("skills-page"),
                    SettingsPageContainer::child,
                )),
        )
    }
}

pub const SCREEN_ID: &str = "S22";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    shell.view("main", SCREEN_ID, window, cx, |_, cx| SkillsScreen::new(cx))
}
