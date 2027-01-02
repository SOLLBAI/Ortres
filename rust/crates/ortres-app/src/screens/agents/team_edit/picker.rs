//! Picks the members of a team (`TeamMemberPicker.tsx`): agents that are in no team, or new ones
//! with just a name.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::InputEvent;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::super::fields::controls::{Line, columns, field};
use super::super::fields::{AgentFields, Kind, strings as f};
use super::super::kit::{AvatarSize, avatar, pressable, provider_model};
use super::super::workspace::Workspace;
use super::super::workspace::document::{self, some_text, text};
use super::super::workspace::form::{ROLE_COLORS, first_model, merge};
use super::super::workspace::providers::find;
use super::super::workspace::team_form::{
    Entry, entry_values, existing_entry, new_entry, suggest_name, unique_name,
};
use super::strings as s;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant};

const TOOLS: &str = "new-member-tools";
const ROW: Pixels = px(44.);
const MOST_ROWS: usize = 5;
/// In a window of its own the list has room for more.
const MOST_ROWS_ALONE: usize = 10;

/// The members after a change.
pub struct Picked(pub Vec<Entry>);

pub struct MemberPicker {
    workspace: Entity<Workspace>,
    members: Vec<Entry>,
    adds_new: bool,
    /// Offers only agents that exist; the page around it has its own way to make one.
    existing_only: bool,
    search: Line,
    fields: Entity<AgentFields>,
    name: Line,
    _enter: Subscription,
}

impl EventEmitter<Picked> for MemberPicker {}

/// Agents that can join a team: the ones in no team.
fn standalone(doc: &Value) -> impl Iterator<Item = &Value> {
    document::list(doc, "agents")
        .iter()
        .filter(|agent| some_text(agent, "groupId").is_none())
}

/// Whether an agent is there that can join a team.
pub fn has_free_agent(doc: &Value) -> bool {
    standalone(doc).next().is_some()
}

fn matches(agent: &Value, query: &str) -> bool {
    query.is_empty()
        || ["name", "role", "harness", "providerLabel"]
            .map(|key| text(agent, key))
            .join(" ")
            .to_lowercase()
            .contains(query)
}

impl MemberPicker {
    pub fn new(workspace: Entity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let adds_new = standalone(workspace.read(cx).doc()).next().is_none();
        let first = workspace.read(cx).providers().first();
        let initial = new_entry("", first, first_model(first), 0).settings;
        let fields = cx.new(|cx| AgentFields::new(workspace.clone(), None, initial, cx));
        cx.observe(&fields, |_, _, cx| cx.notify()).detach();
        let name = Line::new("", s::CALLED, window, cx, |_: &mut Self, _, _, _| {});
        let enter = cx.subscribe_in(&name.state, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.add_new(window, cx);
            }
        });
        cx.observe(&workspace, |_, _, cx| cx.notify()).detach();
        Self {
            workspace,
            members: Vec::new(),
            adds_new,
            existing_only: false,
            search: Line::new(
                "",
                s::SEARCH_AGENTS,
                window,
                cx,
                |_: &mut Self, _, _, cx| {
                    cx.notify();
                },
            ),
            fields,
            name,
            _enter: enter,
        }
    }

    pub fn existing_only(mut self) -> Self {
        self.adds_new = false;
        self.existing_only = true;
        self
    }

    pub fn members(&self) -> &[Entry] {
        &self.members
    }

    pub fn follow(&mut self, members: &[Entry]) {
        if self.members != members {
            self.members = members.to_vec();
        }
    }

    fn change(&mut self, members: Vec<Entry>, cx: &mut Context<Self>) {
        self.members.clone_from(&members);
        cx.emit(Picked(members));
        cx.notify();
    }

    fn holds(&self, id: &str) -> bool {
        self.members
            .iter()
            .any(|member| member.copies.as_deref() == Some(id))
    }

    fn toggle(&mut self, id: &str, cx: &mut Context<Self>) {
        let mut members = self.members.clone();
        if self.holds(id) {
            members.retain(|member| member.copies.as_deref() != Some(id));
        } else {
            members.push(existing_entry(id));
        }
        self.change(members, cx);
    }

    fn add_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.read(cx);
        let values = self.fields.read(cx).values().clone();
        let model = text(&values, "model");
        let Some(provider) = find(workspace.providers(), text(&values, "providerInstanceId"))
        else {
            return;
        };
        if model.trim().is_empty() {
            return;
        }
        let doc = workspace.doc();
        let mut taken: Vec<String> = self
            .members
            .iter()
            .filter_map(|member| entry_values(doc, member))
            .map(|values| text(&values, "name").to_owned())
            .collect();
        let typed = self.name.state.read(cx).value().trim().to_owned();
        let name = if typed.is_empty() {
            let agents = document::list(doc, "agents");
            taken.extend(agents.iter().map(|agent| text(agent, "name").to_owned()));
            suggest_name(&provider.label, &taken)
        } else {
            unique_name(&typed, &taken)
        };
        let mut members = self.members.clone();
        let mut entry = new_entry(&name, Some(provider), model, members.len());
        let mut next = new_entry("", Some(provider), model, 0).settings;
        if let Some(effort) = values.get("effort") {
            next["effort"] = effort.clone();
        }
        merge(&mut entry.settings, &values);
        entry.settings["name"] = json!(name);
        entry.settings["color"] = json!(ROLE_COLORS[members.len() % ROLE_COLORS.len()]);
        members.push(entry);
        self.fields.update(cx, |fields, cx| {
            fields.follow(&next);
            fields.unfold(TOOLS, false, cx);
        });
        self.name.follow("", window, cx);
        self.name.focus(window, cx);
        self.change(members, cx);
    }

    fn source(&self, theme: &Theme, cx: &Context<Self>) -> Div {
        let this = cx.weak_entity();
        two_ways(
            [s::ADD_EXISTING, s::ADD_NEW],
            self.adds_new,
            theme,
            move |adds_new, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.adds_new = adds_new;
                    cx.notify();
                });
            },
        )
    }

    fn row_height(&self) -> Pixels {
        if self.existing_only { ROW } else { px(40.) }
    }

    fn row(&self, agent: &Value, theme: &Theme, cx: &Context<Self>) -> AnyElement {
        let id = text(agent, "id").to_owned();
        let name = text(agent, "name").to_owned();
        let checked = self.holds(&id);
        let providers = self.workspace.read(cx).providers();
        let hover = theme.colors.accent.opacity(0.6);
        let box_id = id.clone();
        div()
            .id(SharedString::from(format!("pick-row-{id}")))
            .h(self.row_height())
            .flex()
            .items_center()
            .gap(px(10.))
            .rounded(theme.sizes.radius_lg)
            .px_2()
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle(&id, cx)))
            .child(
                // The row takes the click too; the box must not turn it over a second time.
                div()
                    .id(SharedString::from(format!("pick-box-{box_id}")))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        Checkbox::new(SharedString::from(format!("pick-{box_id}")))
                            .accessibility_label(name.clone())
                            .checked(checked)
                            .on_change(cx.listener(move |this, _: &bool, _, cx| {
                                this.toggle(&box_id, cx);
                            })),
                    ),
            )
            .child(avatar(
                &name,
                text(agent, "color"),
                some_text(agent, "avatar"),
                AvatarSize::Sm,
                false,
                theme,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .child(name),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(theme.typography.text_3xs)
                            .text_color(theme.colors.muted_foreground)
                            .child(provider_model(providers, agent)),
                    ),
            )
            .when(checked, |this| {
                this.child(
                    Icon::new(IconName::Check)
                        .size(px(14.))
                        .text_color(theme.colors.primary),
                )
            })
            .into_any_element()
    }

    fn existing(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let doc = self.workspace.read(cx).doc();
        let query = self.search.state.read(cx).value().trim().to_lowercase();
        let shown: Vec<String> = standalone(doc)
            .filter(|agent| matches(agent, &query))
            .map(|agent| text(agent, "id").to_owned())
            .collect();
        let empty = if standalone(doc).next().is_none() {
            Some(if self.existing_only {
                s::NONE_FREE
            } else if document::list(doc, "agents").is_empty() {
                s::NO_AGENTS
            } else {
                s::ALL_IN_TEAMS
            })
        } else {
            shown.is_empty().then_some(s::NO_MATCH)
        };
        let most = if self.existing_only {
            MOST_ROWS_ALONE
        } else {
            MOST_ROWS
        };
        let height = self.row_height() * shown.len().min(most) as f32;
        let search = self.search.field("pick-search", s::SEARCH_AGENTS);
        let search = if self.existing_only {
            search
        } else {
            search.font_size(super::FORM_FONT_SIZE)
        };
        let rows = uniform_list(
            "agents-to-pick",
            shown.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                let theme = Theme::installed(cx).clone();
                let doc = this.workspace.read(cx).doc();
                range
                    .filter_map(|at| document::agent(doc, shown.get(at)?))
                    .map(|agent| this.row(agent, &theme, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .h(height);
        div()
            .rounded(theme.sizes.radius_xl)
            .border_1()
            .border_color(theme.colors.border)
            .child(
                div()
                    .border_b_1()
                    .border_color(theme.colors.border.opacity(0.6))
                    .p_2()
                    .child(search),
            )
            .child(match empty {
                Some(words) => empty_words(words, theme),
                None => div().p_1().child(rows),
            })
    }

    fn new_one(
        &mut self,
        narrow: bool,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let workspace = self.workspace.read(cx);
        let values = self.fields.read(cx).values();
        let blocked = find(workspace.providers(), text(values, "providerInstanceId")).is_none()
            || text(values, "model").trim().is_empty();
        let (provider, model, effort, tools) = self.fields.update(cx, |fields, cx| {
            let provider = fields.provider(true, false, s::NO_PROVIDER_AVAILABLE, window, cx);
            let model = fields.model(f::DEFAULT_MODEL, false, window, cx);
            let effort = fields.effort(window, cx);
            let status = fields.tools_status(false, cx);
            let tools = fields.group(
                TOOLS,
                s::NEW_MEMBER_TOOLS,
                f::TOOLS_AND_SKILLS_HINT,
                status,
                cx,
                |fields, cx| {
                    vec![
                        fields
                            .capability_rows(Kind::Skills, f::NO_SKILLS, false, cx)
                            .into_any_element(),
                        fields
                            .capability_rows(Kind::Integrations, s::NO_INTEGRATIONS, false, cx)
                            .into_any_element(),
                        fields
                            .server_rows(s::MCP_AND_TOOLS, false, cx)
                            .into_any_element(),
                    ]
                },
            );
            (provider, model, effort, tools)
        });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .rounded(theme.sizes.radius_xl)
            .border_1()
            .border_color(theme.colors.border)
            .p_3()
            .child(field(
                f::NAME,
                None,
                self.name
                    .field("pick-name", f::NAME)
                    .font_size(super::FORM_FONT_SIZE),
                theme,
            ))
            .child(columns(
                narrow,
                [
                    field(s::RUNS_ON, None, provider, theme).into_any_element(),
                    field(f::MODEL, None, model, theme).into_any_element(),
                ],
            ))
            .children(effort.map(|control| field(f::EFFORT, None, control, theme)))
            .child(tools)
            .child(
                div().flex().justify_end().child(
                    Button::new("pick-add")
                        .label(s::ADD_TO_TEAM)
                        .icon(IconName::Plus)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Xs)
                        .disabled(blocked)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.add_new(window, cx);
                        })),
                ),
            )
    }
}

/// The two ways to add a member, side by side. `second` marks the one on the right as shown.
pub fn two_ways(
    labels: [&'static str; 2],
    second: bool,
    theme: &Theme,
    on_pick: impl Fn(bool, &mut App) + 'static,
) -> Div {
    let [first_label, second_label] = labels;
    let on_pick = std::rc::Rc::new(on_pick);
    let tabs = [(false, first_label), (true, second_label)].map(|(at, label)| {
        let active = second == at;
        let words = theme.colors.foreground;
        let on_pick = on_pick.clone();
        pressable(label, theme)
            .aria_selected(active)
            .flex_1()
            .text_center()
            .rounded(theme.sizes.radius_md)
            .px_2()
            .py(px(5.))
            .text_size(theme.typography.text_3xs)
            .font_weight(FontWeight::MEDIUM)
            .map(|this| {
                if active {
                    this.bg(theme.colors.background).shadow_sm()
                } else {
                    this.text_color(theme.colors.muted_foreground)
                        .hover(move |style| style.text_color(words))
                }
            })
            .on_click(move |_, _, cx| on_pick(at, cx))
            .child(label)
    });
    div()
        .flex()
        .items_center()
        .gap_1()
        .rounded(theme.sizes.radius_lg)
        .bg(theme.colors.muted.opacity(0.7))
        .p(px(2.))
        .children(tabs)
}

fn empty_words(words: &'static str, theme: &Theme) -> Div {
    div()
        .px_3()
        .py_4()
        .text_center()
        .text_size(theme.typography.text_2xs)
        .text_color(theme.colors.muted_foreground)
        .child(words)
}

impl Render for MemberPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let narrow = super::super::fields::frame::is_narrow(window);
        let source = (!self.existing_only).then(|| self.source(&theme, cx));
        let content = if self.adds_new {
            self.new_one(narrow, &theme, window, cx)
        } else {
            self.existing(&theme, cx)
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .children(source)
            .child(content)
    }
}
