//! The settings of an agent as form fields. The create window, the member window of a new team
//! and the agent window put the same fields in their own order.

pub mod avatar;
pub mod controls;
pub mod frame;
pub mod strings;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use self::avatar::{AvatarPicker, Look, Picked};
use self::controls::{Block, Choice, Group, Line, Several, as_model_picker, caption, field, note};
use self::strings as s;
use super::kit::pressable;
use super::strings as page;
use super::workspace::Workspace;
use super::workspace::access;
use super::workspace::catalog::{self, Capability, capabilities, is_tool_of};
use super::workspace::document::{flag, list, number, some_text, text, texts};
use super::workspace::form::{self, EXECUTION_MODES, ROLE_TEMPLATES, mode_label};
use super::workspace::providers::{Provider, find};
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, InlineButton, SelectOption};

const TEAM_DEFAULT: &str = "__team_default__";
const ROOT: &str = "root";

/// The fields the user changed, with their new values. A cleared one is null.
pub struct Changed(pub Value);

/// How the row of a Marketplace item is drawn and which list it changes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Skills,
    Integrations,
}

impl Kind {
    fn key(self) -> &'static str {
        match self {
            Self::Skills => "skills",
            Self::Integrations => "integrations",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Skills => s::SKILLS,
            Self::Integrations => s::INTEGRATIONS,
        }
    }
}

pub struct AgentFields {
    workspace: Entity<Workspace>,
    /// The agent whose own Marketplace items apply; a new agent has none.
    agent_id: Option<String>,
    values: Value,
    lines: HashMap<&'static str, Line>,
    blocks: HashMap<&'static str, Block>,
    choices: HashMap<&'static str, Choice>,
    several: HashMap<&'static str, Several>,
    avatar: Entity<AvatarPicker>,
    open: HashSet<&'static str>,
    _follow: [Subscription; 2],
}

impl EventEmitter<Changed> for AgentFields {}

impl AgentFields {
    pub fn new(
        workspace: Entity<Workspace>,
        agent_id: Option<String>,
        values: Value,
        cx: &mut Context<Self>,
    ) -> Self {
        let avatar = cx.new(|_| AvatarPicker::new());
        let follow = [
            cx.observe(&workspace, |_, _, cx| cx.notify()),
            cx.subscribe(&avatar, |this, _, Picked(avatar), cx| {
                this.change(json!({ "avatar": avatar }), cx);
            }),
        ];
        workspace.update(cx, Workspace::load_catalog);
        Self {
            workspace,
            agent_id,
            values,
            lines: HashMap::new(),
            blocks: HashMap::new(),
            choices: HashMap::new(),
            several: HashMap::new(),
            avatar,
            open: HashSet::new(),
            _follow: follow,
        }
    }

    pub fn values(&self) -> &Value {
        &self.values
    }

    /// Takes values that were changed somewhere else, without telling the page.
    pub fn follow(&mut self, values: &Value) {
        if self.values != *values {
            self.values.clone_from(values);
        }
    }

    pub fn change(&mut self, patch: Value, cx: &mut Context<Self>) {
        form::merge(&mut self.values, &patch);
        cx.emit(Changed(patch));
        cx.notify();
    }

    fn change_one(&mut self, key: &str, value: Value, cx: &mut Context<Self>) {
        self.change(json!({ key: value }), cx);
    }

    pub fn focus(&self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(line) = self.lines.get(key) {
            line.focus(window, cx);
        } else if let Some(choice) = self.choices.get(key) {
            choice.focus(window, cx);
        }
    }

    pub fn is_focused(&self, key: &str, window: &Window, cx: &App) -> bool {
        self.lines
            .get(key)
            .is_some_and(|line| line.state.focus_handle(cx).is_focused(window))
    }

    /// Whether the field of `key` has been drawn.
    #[cfg(test)]
    pub fn drew(&self, key: &str) -> bool {
        self.lines.contains_key(key)
    }

    pub fn line(
        &mut self,
        key: &'static str,
        label: &'static str,
        placeholder: &'static str,
        invalid: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let value = text(&self.values, key).to_owned();
        let line = self.lines.entry(key).or_insert_with(|| {
            Line::new(
                &value,
                placeholder,
                window,
                cx,
                move |this: &mut Self, value, _, cx| {
                    this.change_one(key, json!(value), cx);
                },
            )
        });
        line.follow(&value, window, cx);
        line.field(format!("agent-{key}"), label)
            .invalid(invalid)
            .into_any_element()
    }

    pub fn block(
        &mut self,
        key: &'static str,
        label: &'static str,
        placeholder: &'static str,
        height: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let value = text(&self.values, key).to_owned();
        let block = self.blocks.entry(key).or_insert_with(|| {
            Block::new(
                &value,
                placeholder,
                window,
                cx,
                move |this: &mut Self, value, _, cx| {
                    this.change_one(key, json!(value), cx);
                },
            )
        });
        block.follow(&value, window, cx);
        block
            .field(format!("agent-{key}"), label, height)
            .into_any_element()
    }

    pub fn depth(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        const KEY: &str = "maxDelegationDepth";
        let value = number(&self.values, KEY).to_string();
        let line = self.lines.entry(KEY).or_insert_with(|| {
            Line::new(&value, "", window, cx, |this: &mut Self, value, _, cx| {
                let depth = value.trim().parse::<u64>().unwrap_or_default().min(8);
                this.change_one(KEY, json!(depth), cx);
            })
        });
        line.follow(&value, window, cx);
        line.field("agent-depth", s::DEPTH).into_any_element()
    }

    pub fn avatar(&mut self, unnamed: &str, cx: &mut Context<Self>) -> AnyElement {
        let name = some_text(&self.values, "name")
            .unwrap_or(unnamed)
            .to_owned();
        let color = text(&self.values, "color").to_owned();
        let value = some_text(&self.values, "avatar").map(str::to_owned);
        self.avatar.update(cx, |picker, _| {
            picker.follow(&name, &color, value.as_deref());
        });
        self.avatar.clone().into_any_element()
    }

    /// The avatar as one large picture that opens its choices when it is pressed.
    pub fn face(&mut self, unnamed: &str, cx: &mut Context<Self>) -> AnyElement {
        self.avatar.update(cx, |picker, _| picker.look(Look::Face));
        self.avatar(unnamed, cx)
    }

    pub fn colors(
        &self,
        id: &'static str,
        label: &'static str,
        ring: bool,
        cx: &Context<Self>,
    ) -> Div {
        let this = cx.weak_entity();
        avatar::swatches(
            id,
            label,
            text(&self.values, "color"),
            ring,
            Theme::installed(cx),
            move |color, _, cx| {
                let _ = this.update(cx, |this, cx| this.change_one("color", json!(color), cx));
            },
        )
    }

    /// The provider. A switch keeps the same model, or takes the first one of the new provider.
    pub fn provider(
        &mut self,
        take_first_model: bool,
        disabled: bool,
        missing: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let options = self
            .workspace
            .read(cx)
            .providers()
            .iter()
            .map(|provider| SelectOption::new(provider.id.clone(), provider.label.clone()))
            .collect();
        let missing = some_text(&self.values, "providerLabel")
            .unwrap_or(missing)
            .to_owned();
        let choice = self.choices.entry("providerInstanceId").or_insert_with(|| {
            Choice::new(false, window, cx, move |this: &mut Self, id, _, cx| {
                let patch = {
                    let providers = this.workspace.read(cx).providers();
                    let patch = form::provider_switch(&this.values, id, providers);
                    patch.map(|mut patch| {
                        if take_first_model {
                            patch["model"] = json!(form::first_model(find(providers, id)));
                        }
                        form::fit_effort(&this.values, &mut patch, providers);
                        patch
                    })
                };
                if let Some(patch) = patch {
                    this.change(patch, cx);
                }
            })
        });
        choice
            .show(
                options,
                text(&self.values, "providerInstanceId"),
                missing,
                window,
                cx,
            )
            .accessibility_label(s::PROVIDER)
            .disabled(disabled)
            .into_any_element()
    }

    pub fn model(
        &mut self,
        placeholder: &'static str,
        disabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let provider = text(&self.values, "providerInstanceId");
        let options = model_options(find(self.workspace.read(cx).providers(), provider));
        let none = options.is_empty();
        let choice = self.choices.entry("model").or_insert_with(|| {
            Choice::new(true, window, cx, |this: &mut Self, slug, _, cx| {
                let mut patch = json!({ "model": slug });
                form::fit_effort(
                    &this.values,
                    &mut patch,
                    this.workspace.read(cx).providers(),
                );
                this.change(patch, cx);
            })
        });
        let control = choice.show(
            options,
            text(&self.values, "model"),
            placeholder,
            window,
            cx,
        );
        as_model_picker(control)
            .accessibility_label(s::MODEL)
            .disabled(disabled || none)
            .into_any_element()
    }

    /// The reasoning effort, when the model has a choice of it.
    pub fn effort(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let descriptor =
            form::effort_options(self.workspace.read(cx).providers(), &self.values)?.clone();
        let options = list(&descriptor, "options")
            .iter()
            .map(|option| {
                SelectOption::new(
                    text(option, "id").to_owned(),
                    text(option, "label").to_owned(),
                )
            })
            .collect();
        let choice = self.choices.entry("effort").or_insert_with(|| {
            Choice::new(false, window, cx, |this: &mut Self, effort, _, cx| {
                this.change_one("effort", json!(effort), cx);
            })
        });
        let shown = form::shown_effort(&self.values, &descriptor);
        Some(
            choice
                .show(options, shown, s::CHOOSE_EFFORT, window, cx)
                .accessibility_label(s::EFFORT)
                .into_any_element(),
        )
    }

    /// `AccessLevelPicker`. A team default is offered when the team has one.
    pub fn access(
        &mut self,
        team_default: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let default_label =
            team_default.map(|mode| page::with(s::TEAM_DEFAULT, "label", mode_label(mode)));
        let options = default_label
            .map(|label| SelectOption::new(TEAM_DEFAULT, label))
            .into_iter()
            .chain(EXECUTION_MODES.map(|mode| {
                let config = self.workspace.read(cx).config();
                match access::mode_denial(config, mode) {
                    None => SelectOption::new(mode, mode_label(mode)),
                    Some(why) => {
                        let label = format!("{} ({why})", mode_label(mode));
                        SelectOption::new(mode, label).disabled(true)
                    }
                }
            }))
            .collect();
        let choice = self.choices.entry("executionMode").or_insert_with(|| {
            Choice::new(false, window, cx, |this: &mut Self, picked, _, cx| {
                let follows = picked == TEAM_DEFAULT;
                let mode = if follows {
                    some_text(&this.values, "executionMode").unwrap_or("supervised")
                } else {
                    picked
                };
                let patch = json!({ "executionMode": mode, "followsTeamAccess": follows });
                this.change(patch, cx);
            })
        });
        let value = if team_default.is_some() && flag(&self.values, "followsTeamAccess") {
            TEAM_DEFAULT
        } else {
            some_text(&self.values, "executionMode").unwrap_or("supervised")
        };
        choice
            .show(options, value, "", window, cx)
            .accessibility_label(s::ACCESS_LEVEL)
            .into_any_element()
    }

    pub fn parent(
        &mut self,
        candidates: &[(String, String)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let options = std::iter::once(SelectOption::new(ROOT, s::ROOT_AGENT))
            .chain(
                candidates
                    .iter()
                    .map(|(id, name)| SelectOption::new(id.clone(), name.clone())),
            )
            .collect();
        let choice = self.choices.entry("parentId").or_insert_with(|| {
            Choice::new(false, window, cx, |this: &mut Self, picked, _, cx| {
                let parent = (picked != ROOT).then_some(picked);
                this.change_one("parentId", json!(parent), cx);
            })
        });
        let value = some_text(&self.values, "parentId").unwrap_or(ROOT);
        choice
            .show(options, value, s::PARENT_AGENT, window, cx)
            .accessibility_label(s::PARENT)
            .into_any_element()
    }

    /// A foldable group of fields. Its content is only made while it is open.
    pub fn group(
        &mut self,
        id: &'static str,
        title: &'static str,
        hint: &'static str,
        status: Option<(SharedString, bool)>,
        cx: &mut Context<Self>,
        content: impl FnOnce(&mut Self, &mut Context<Self>) -> Vec<AnyElement>,
    ) -> AnyElement {
        let open = self.open.contains(id);
        let children = if open { content(self, cx) } else { Vec::new() };
        let this = cx.weak_entity();
        Group {
            id,
            title,
            hint: Some(hint),
            status,
            fold: Some((
                open,
                Rc::new(move |_, cx| {
                    let _ = this.update(cx, |this, cx| this.unfold(id, !open, cx));
                }),
            )),
        }
        .show(children, Theme::installed(cx))
        .into_any_element()
    }

    pub fn unfold(&mut self, id: &'static str, open: bool, cx: &mut Context<Self>) {
        if open {
            self.open.insert(id);
        } else {
            self.open.remove(id);
        }
        cx.notify();
    }

    fn picked(&self, key: &str) -> Vec<String> {
        texts(&self.values, key)
    }

    fn installed<'a>(&self, items: &'a [Value], category: &str, cx: &App) -> Vec<&'a Value> {
        let workspace = self.workspace.read(cx);
        let project = workspace
            .project()
            .map_or("", |project| project.id.as_str());
        catalog::installed(items, category, project, self.agent_id.as_deref())
    }

    fn rows(&self, kind: Kind, cx: &App) -> Vec<Capability> {
        let items = self.workspace.read(cx).catalog().items();
        let available: Vec<(String, String)> = match kind {
            // An agent keeps a skill by its name.
            Kind::Skills => self
                .installed(&items, "skill", cx)
                .iter()
                .map(|item| (text(item, "name").to_owned(), text(item, "name").to_owned()))
                .collect(),
            Kind::Integrations => self
                .installed(&items, "integration", cx)
                .iter()
                .map(|item| (text(item, "id").to_owned(), text(item, "name").to_owned()))
                .collect(),
        };
        capabilities(&available, &self.picked(kind.key()))
    }

    fn servers(&self, cx: &App) -> Vec<(Capability, Vec<(String, String)>)> {
        let items = self.workspace.read(cx).catalog().items();
        let servers = self.installed(&items, "mcp", cx);
        let available: Vec<(String, String)> = servers
            .iter()
            .map(|item| (text(item, "id").to_owned(), text(item, "name").to_owned()))
            .collect();
        capabilities(&available, &self.picked("mcpServers"))
            .into_iter()
            .map(|server| {
                let tools = servers
                    .iter()
                    .find(|item| text(item, "id") == server.id)
                    .map(|item| catalog::tool_keys(item))
                    .unwrap_or_default();
                (server, tools)
            })
            .collect()
    }

    /// The tools whose server the agent does not have. They still need a way out.
    fn orphans(&self) -> Vec<Capability> {
        let servers = self.picked("mcpServers");
        let orphans: Vec<String> = self
            .picked("mcpTools")
            .into_iter()
            .filter(|key| {
                catalog::parse_tool_key(key)
                    .is_none_or(|(server, _)| !servers.iter().any(|id| id == server))
            })
            .collect();
        capabilities(&[], &orphans)
    }

    fn toggle(&mut self, key: &str, id: &str, on: bool, cx: &mut Context<Self>) {
        let mut picked = self.picked(key);
        picked.retain(|held| held != id);
        if on {
            picked.push(id.to_owned());
        }
        let mut patch = json!({ key: picked });
        if key == "mcpServers" {
            let mut tools = self.picked("mcpTools");
            if on {
                let server = self.servers(cx).into_iter().find(|(it, _)| it.id == id);
                for (tool, _) in server.map(|(_, tools)| tools).unwrap_or_default() {
                    if !tools.contains(&tool) {
                        tools.push(tool);
                    }
                }
            } else {
                tools.retain(|tool| !is_tool_of(tool, id));
            }
            patch["mcpTools"] = json!(tools);
        }
        self.change(patch, cx);
    }

    /// `CapabilityRow`: a checkbox, or a way to take away an item that is gone.
    fn row(&self, key: &'static str, entry: &Capability, cx: &Context<Self>) -> AnyElement {
        let theme = Theme::installed(cx);
        let id = entry.id.clone();
        let row = div().flex().items_center().gap_2().px_1().py_1().text_xs();
        let label = div()
            .flex_1()
            .min_w_0()
            .truncate()
            .child(entry.label.clone());
        if entry.unavailable {
            return row
                .child(label)
                .child(note(s::UNAVAILABLE, theme))
                .child(
                    remove_button(key, entry, theme).on_click(
                        cx.listener(move |this, _, _, cx| this.toggle(key, &id, false, cx)),
                    ),
                )
                .into_any_element();
        }
        row.child(
            Checkbox::new(SharedString::from(format!("{key}-{}", entry.id)))
                .accessibility_label(entry.label.clone())
                .checked(entry.checked)
                .on_change(cx.listener(move |this, on: &bool, _, cx| {
                    this.toggle(key, &id, *on, cx);
                })),
        )
        .child(label)
        .into_any_element()
    }

    /// The installed items of one kind as checkboxes, or `empty`.
    pub fn capability_rows(
        &self,
        kind: Kind,
        empty: &'static str,
        marketplace_link: bool,
        cx: &Context<Self>,
    ) -> Div {
        let theme = Theme::installed(cx);
        let rows = self.rows(kind, cx);
        let none = rows.is_empty();
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap_1()
            .child(caption(kind.title()))
            .when(none, |this| this.child(note(empty, theme)))
            .when(none && marketplace_link, |this| {
                this.child(marketplace_button(kind.key()))
            })
            .children(rows.iter().map(|entry| self.row(kind.key(), entry, cx)))
    }

    /// The MCP servers with their tools under them, as checkboxes.
    pub fn server_rows(
        &self,
        title: &'static str,
        marketplace_link: bool,
        cx: &Context<Self>,
    ) -> Div {
        let theme = Theme::installed(cx);
        let servers = self.servers(cx);
        let orphans = self.orphans();
        let none = servers.is_empty() && orphans.is_empty();
        let tools = self.picked("mcpTools");
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap_1()
            .child(caption(title))
            .when(none, |this| this.child(note(s::NO_MCP_SERVERS, theme)))
            .when(none && marketplace_link, |this| {
                this.child(marketplace_button("mcp"))
            })
            .children(servers.iter().map(|(server, available)| {
                let held: Vec<String> = tools
                    .iter()
                    .filter(|key| is_tool_of(key, &server.id))
                    .cloned()
                    .collect();
                let shown = server.checked && !server.unavailable;
                div()
                    .child(self.row("mcpServers", server, cx))
                    .when(shown, |this| {
                        this.child(
                            div().ml_6().children(
                                capabilities(available, &held)
                                    .iter()
                                    .map(|tool| self.row("mcpTools", tool, cx)),
                            ),
                        )
                    })
            }))
            .when(!orphans.is_empty(), |this| {
                this.child(caption(s::UNAVAILABLE_TOOLS))
                    .children(orphans.iter().map(|tool| self.row("mcpTools", tool, cx)))
            })
    }

    /// Why the Marketplace items cannot be shown now, with a way to try again.
    pub fn catalog_state(&self, loading: &'static str, cx: &Context<Self>) -> Option<AnyElement> {
        let theme = Theme::installed(cx);
        let catalog = self.workspace.read(cx).catalog();
        if let Some(error) = catalog.error() {
            return Some(
                div()
                    .rounded(theme.sizes.radius_lg)
                    .border_1()
                    .border_color(theme.colors.destructive.opacity(0.4))
                    .bg(theme.colors.destructive.opacity(0.05))
                    .p_3()
                    .child(controls::problem(error.clone(), theme))
                    .child(
                        div().mt_2().flex().child(
                            Button::new("catalog-retry")
                                .label(s::RETRY)
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.workspace.update(cx, Workspace::reload_catalog);
                                })),
                        ),
                    )
                    .into_any_element(),
            );
        }
        catalog
            .is_loading()
            .then(|| note(loading, theme).into_any_element())
    }

    /// How many things the agent can use, or that one of them is gone.
    pub fn tools_status(&self, own_tools: bool, cx: &App) -> Option<(SharedString, bool)> {
        let catalog = self.workspace.read(cx).catalog();
        let gone = |entries: &[Capability]| entries.iter().any(|entry| entry.unavailable);
        let servers = self.servers(cx);
        let tools: Vec<(String, String)> = servers
            .iter()
            .flat_map(|(_, tools)| tools.clone())
            .collect();
        let broken = catalog.error().is_some()
            || !catalog.is_loading()
                && (gone(&self.rows(Kind::Skills, cx))
                    || gone(&self.rows(Kind::Integrations, cx))
                    || servers.iter().any(|(server, _)| server.unavailable)
                    || gone(&capabilities(&tools, &self.picked("mcpTools"))));
        if broken {
            return Some((s::NEEDS_ATTENTION.into(), true));
        }
        let count: usize = ["skills", "mcpServers", "integrations"]
            .into_iter()
            .chain(own_tools.then_some("tools"))
            .map(|key| self.picked(key).len())
            .sum();
        (count > 0).then(|| {
            let label = page::with(s::SELECTED, "count", &count.to_string());
            (label.into(), false)
        })
    }

    /// The lists of the agent window (`MultiSelectPicker`), one under the other.
    pub fn pickers(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut tools: Vec<String> = Vec::new();
        let own = self.picked("tools");
        for tool in ROLE_TEMPLATES
            .iter()
            .flat_map(|template| template.tools.iter().map(ToString::to_string))
            .chain(own.iter().cloned())
        {
            if !tools.contains(&tool) {
                tools.push(tool);
            }
        }
        let tools: Vec<(String, String)> =
            tools.into_iter().map(|tool| (tool.clone(), tool)).collect();
        let mut lists = vec![self.picker(
            "tools",
            s::TOOLS,
            s::NO_TOOLS,
            &capabilities(&tools, &own),
            window,
            cx,
        )];
        if let Some(state) = self.catalog_state(s::LOADING_SKILLS, cx) {
            lists.push(state);
            return lists;
        }
        let servers = self.servers(cx);
        let server_tools: Vec<(String, String)> = servers
            .iter()
            .flat_map(|(_, tools)| tools.clone())
            .collect();
        let server_rows: Vec<Capability> = servers.into_iter().map(|(server, _)| server).collect();
        let mut tool_rows = capabilities(&server_tools, &self.picked("mcpTools"));
        for row in tool_rows.iter_mut().filter(|row| row.unavailable) {
            if let Some((_, tool)) = catalog::parse_tool_key(&row.id) {
                row.label = tool.to_owned();
            }
        }
        let skills = self.rows(Kind::Skills, cx);
        let integrations = self.rows(Kind::Integrations, cx);
        for (key, title, empty, rows) in [
            ("skills", s::SKILLS, s::NONE_INSTALLED, skills),
            ("mcpServers", s::MCP_SERVERS, s::NONE_INSTALLED, server_rows),
            ("mcpTools", s::MCP_TOOLS, s::NONE_INSTALLED, tool_rows),
            (
                "integrations",
                s::INTEGRATIONS,
                s::NONE_CONNECTED,
                integrations,
            ),
        ] {
            lists.push(self.picker(key, title, empty, &rows, window, cx));
        }
        lists
    }

    fn picker(
        &mut self,
        key: &'static str,
        title: &'static str,
        placeholder: &'static str,
        rows: &[Capability],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let picked = self.picked(key);
        let options = rows
            .iter()
            .map(|row| {
                let label = if row.unavailable {
                    format!("{} · {}", row.label, s::UNAVAILABLE)
                } else {
                    row.label.clone()
                };
                SelectOption::new(row.id.clone(), label)
            })
            .collect();
        let several = self.several.entry(key).or_insert_with(|| {
            Several::new(window, cx, move |this: &mut Self, values, _, cx| {
                this.set_picked(key, values, cx);
            })
        });
        let control = several.show(options, &picked, placeholder, window, cx);
        let theme = Theme::installed(cx);
        let chips = picked.iter().filter_map(|id| {
            let row = rows.iter().find(|row| row.id == *id)?;
            let id = id.clone();
            Some(
                div()
                    .flex()
                    .items_center()
                    .max_w_full()
                    .gap_1()
                    .rounded_full()
                    .border_1()
                    .border_color(theme.colors.border)
                    .bg(theme.colors.muted.opacity(0.6))
                    .pl_2()
                    .pr_1()
                    .text_size(theme.typography.text_3xs)
                    .child(div().min_w_0().truncate().child(row.label.clone()))
                    .when(row.unavailable, |this| {
                        this.child(note(s::UNAVAILABLE, theme))
                    })
                    .child(remove_button(key, row, theme).on_click(cx.listener(
                        move |this, _, _, cx| {
                            let mut picked = this.picked(key);
                            picked.retain(|held| *held != id);
                            this.set_picked(key, picked, cx);
                        },
                    ))),
            )
        });
        let chips: Vec<_> = chips.collect();
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(px(6.))
            .child(caption(title))
            .when(!chips.is_empty(), |this| {
                this.child(div().flex().flex_wrap().gap_1().children(chips))
            })
            .child(control)
            .into_any_element()
    }

    /// Tools of a server that is taken away go with it.
    fn set_picked(&mut self, key: &str, values: Vec<String>, cx: &mut Context<Self>) {
        let mut patch = json!({ key: values });
        if key == "mcpServers" {
            let removed: Vec<String> = self
                .picked(key)
                .into_iter()
                .filter(|id| !values.contains(id))
                .collect();
            let mut tools = self.picked("mcpTools");
            tools.retain(|tool| !removed.iter().any(|id| is_tool_of(tool, id)));
            patch["mcpTools"] = json!(tools);
        }
        self.change(patch, cx);
    }

    /// Whether the chosen model is gone from its provider.
    pub fn model_missing(&self, cx: &App) -> bool {
        form::is_model_missing(
            self.workspace.read(cx).providers(),
            text(&self.values, "providerInstanceId"),
            text(&self.values, "model"),
        )
    }
}

pub fn model_options(provider: Option<&Provider>) -> Vec<SelectOption> {
    provider
        .map(|provider| {
            provider
                .models
                .iter()
                .map(|model| SelectOption::new(model.slug.clone(), model.name.clone()))
                .collect()
        })
        .unwrap_or_default()
}

fn remove_button(
    key: &str,
    entry: &Capability,
    theme: &Theme,
) -> impl StatefulInteractiveElement + ParentElement + Styled + IntoElement + use<> {
    let hover = theme.colors.foreground.opacity(0.1);
    pressable(
        SharedString::from(format!("remove-{key}-{}", entry.id)),
        theme,
    )
    .aria_label(page::with(s::REMOVE, "name", &entry.label))
    .flex_none()
    .size_4()
    .flex()
    .items_center()
    .justify_center()
    .rounded_full()
    .text_color(theme.colors.muted_foreground)
    .hover(move |style| style.bg(hover))
    .child(gpui_kit::component::Icon::new(gpui_kit::assets::IconName::X).size(px(10.)))
}

fn marketplace_button(id: &str) -> Div {
    div().flex().child(
        InlineButton::new(format!("marketplace-{id}"), s::OPEN_MARKETPLACE)
            .on_click(|_, _, cx| crate::shell::navigate("/marketplace", cx)),
    )
}

/// A caption over a control, for the fields whose control comes from [`AgentFields`].
pub fn labelled(
    label: &'static str,
    hint: Option<&'static str>,
    control: AnyElement,
    cx: &App,
) -> AnyElement {
    field(label, hint, control, Theme::installed(cx)).into_any_element()
}
