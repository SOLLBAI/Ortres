//! The window that makes an agent (`CreateWorkspaceFrame.tsx`). The same page makes a team when
//! its link asks for one; [`super::team_edit`] draws that.

mod strings;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use self::strings as s;
use super::fields::controls::{Choice, caption, columns, field, note, problem};
use super::fields::{AgentFields, Kind, frame, labelled, strings as f};
use super::kit::{self, pressable};
use super::strings::with;
use super::team_edit::picker::{MemberPicker, has_free_agent, two_ways};
use super::workspace::document::{self, manager_id, some_text, text};
use super::workspace::form::{self, Issue};
use super::workspace::providers::find;
use super::workspace::team_form::{
    agent_names, build_members, is_name_deleted, is_taken, taken_words,
};
use super::workspace::{Conversation, Workspace, catalog, edits};
use crate::shell::Shell;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton, SelectOption, TextareaField};

pub const SCREEN_ID: &str = "A6";
pub const IMPLEMENTED: bool = true;

const CUSTOM: &str = "custom";

pub fn render(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    let route = shell.route().clone();
    let template = route.query_value("template");
    let is_team = match route.query_value("type").as_deref() {
        Some("team") => true,
        Some("agent") => false,
        _ => template
            .as_deref()
            .and_then(form::template)
            .is_some_and(|template| template.team),
    };
    if is_team {
        return super::team_edit::render(shell, window, cx);
    }
    let request = Request {
        template,
        parent: route.query_value("parent"),
        group: route.query_value("groupId"),
    };
    let workspace = Workspace::shared(cx);
    let key = format!("{SCREEN_ID}:{}", route.href());
    shell.view("main", key, window, cx, |window, cx| {
        CreateAgent::new(workspace, request, window, cx)
    })
}

/// What the link that opened the window asks for.
#[derive(Clone, Debug, Default)]
pub struct Request {
    pub template: Option<String>,
    pub parent: Option<String>,
    /// The team whose menu opened the window. The new agent joins it.
    pub group: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Basics,
    Model,
    Skills,
    Behaviour,
    Placement,
}

impl Step {
    const ALL: [Self; 5] = [
        Self::Basics,
        Self::Model,
        Self::Skills,
        Self::Behaviour,
        Self::Placement,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Basics => "Basics",
            Self::Model => "Model",
            Self::Skills => "Skills & MCP",
            Self::Behaviour => "Behaviour",
            Self::Placement => "Placement",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Basics => "Name the workspace and describe its job.",
            Self::Model => "Choose the provider and model.",
            Self::Skills => "Equip installed marketplace resources.",
            Self::Behaviour => "Set instructions and autonomy.",
            Self::Placement => "Place the agent in the org chart.",
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::Basics => IconName::Bot,
            Self::Model => IconName::Cpu,
            Self::Skills => IconName::Puzzle,
            Self::Behaviour => IconName::SlidersHorizontal,
            Self::Placement => IconName::Workflow,
        }
    }

    fn at(self) -> usize {
        Self::ALL.iter().position(|step| *step == self).unwrap_or(0)
    }
}

fn step_of(issue: Issue) -> Step {
    match issue {
        Issue::Name | Issue::NameTaken => Step::Basics,
        Issue::Provider | Issue::Model => Step::Model,
    }
}

fn key_of(issue: Issue) -> &'static str {
    match issue {
        Issue::Name | Issue::NameTaken => "name",
        Issue::Provider => "providerInstanceId",
        Issue::Model => "model",
    }
}

pub struct CreateAgent {
    workspace: Entity<Workspace>,
    request: Request,
    /// The form, once the workspace is there to fill it.
    fields: Option<Entity<AgentFields>>,
    description: Entity<gpui_kit::component::input::TextareaState>,
    template: Choice,
    template_applied: bool,
    /// Picks agents that exist, in the window that adds to a team.
    picker: Entity<MemberPicker>,
    /// Whether that window makes an agent. Unset until one of its two ways is pressed.
    makes_new: Option<bool>,
    step: Step,
    /// Set after Next or a chip pointed at what is missing.
    tried_next: bool,
    name_touched: bool,
    name_had_focus: bool,
    /// The agent that is being saved.
    creating: Option<String>,
    error: Option<SharedString>,
    _workspace: Subscription,
}

impl CreateAgent {
    pub fn new(
        workspace: Entity<Workspace>,
        request: Request,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let changes = cx.observe(&workspace, |this, _, cx| {
            this.follow_save(cx);
            cx.notify();
        });
        let template = Choice::new(false, window, cx, |this: &mut Self, id, _, cx| {
            this.apply_template(id, cx);
        });
        let picker = cx.new(|cx| MemberPicker::new(workspace.clone(), window, cx).existing_only());
        cx.observe(&picker, |_, _, cx| cx.notify()).detach();
        Self {
            workspace,
            request,
            fields: None,
            description: crate::ui::input::textarea_state(window, cx, s::DESCRIBE_ROLE_EXAMPLE),
            template,
            template_applied: false,
            picker,
            makes_new: None,
            step: Step::Basics,
            tried_next: false,
            name_touched: false,
            name_had_focus: false,
            creating: None,
            error: None,
            _workspace: changes,
        }
    }

    pub fn show(&mut self, step: Step) {
        self.makes_new = Some(true);
        self.step = step;
    }

    fn team<'a>(&self, doc: &'a Value) -> Option<&'a Value> {
        document::group(doc, self.request.group.as_deref()?)
            .filter(|group| !document::is_deleted(group))
    }

    fn fields(&mut self, cx: &mut Context<Self>) -> Entity<AgentFields> {
        if let Some(fields) = &self.fields {
            return fields.clone();
        }
        let workspace = self.workspace.read(cx);
        let mut draft = form::initial_draft(workspace.providers().first());
        let template = self
            .request
            .template
            .as_deref()
            .and_then(form::template)
            .filter(|template| !template.team);
        if let Some(template) = template {
            form::merge(&mut draft, &form::template_fields(template));
            self.template_applied = true;
        }
        let parent = self
            .request
            .parent
            .as_deref()
            .or_else(|| manager_id(self.team(workspace.doc())?));
        draft["parentId"] = json!(parent);
        let fields = cx.new(|cx| AgentFields::new(self.workspace.clone(), None, draft, cx));
        cx.observe(&fields, |_, _, cx| cx.notify()).detach();
        self.fields = Some(fields.clone());
        fields
    }

    /// The providers can come after the window. A draft without one takes the first.
    fn adopt_provider(&self, fields: &Entity<AgentFields>, cx: &mut Context<Self>) {
        if some_text(fields.read(cx).values(), "providerInstanceId").is_some() {
            return;
        }
        let Some(provider) = self.workspace.read(cx).providers().first() else {
            return;
        };
        let mut values = fields.read(cx).values().clone();
        form::merge(
            &mut values,
            &json!({
                "providerInstanceId": provider.id,
                "providerLabel": provider.label,
                "model": form::first_model(Some(provider)),
            }),
        );
        fields.update(cx, |fields, _| fields.follow(&values));
    }

    fn is_name_deleted(&self, fields: &Entity<AgentFields>, cx: &App) -> bool {
        let doc = self.workspace.read(cx).doc();
        let team = self.team(doc).and_then(|team| some_text(team, "id"));
        is_name_deleted(doc, team, text(fields.read(cx).values(), "name"))
    }

    fn issues(&self, fields: &Entity<AgentFields>, cx: &App) -> Vec<Issue> {
        let (workspace, values) = (self.workspace.read(cx), fields.read(cx).values());
        let mut issues = form::issues(values, workspace.providers());
        let team = self
            .team(workspace.doc())
            .and_then(|team| some_text(team, "id"));
        // The agent being saved is in the list itself.
        let names = agent_names(workspace.doc(), team, self.creating.as_deref());
        if is_taken(text(values, "name"), &names) {
            issues.insert(0, Issue::NameTaken);
        }
        issues
    }

    fn point_at(&mut self, issue: Issue, window: &mut Window, cx: &mut Context<Self>) {
        self.step = step_of(issue);
        self.tried_next = true;
        let Some(fields) = self.fields.clone() else {
            return;
        };
        // The field of another step is made when that step is drawn.
        cx.defer_in(window, move |_, window, cx| {
            window.on_next_frame(move |window, cx| {
                fields.update(cx, |fields, cx| fields.focus(key_of(issue), window, cx));
            });
            cx.notify();
        });
        cx.notify();
    }

    /// Goes to a step. On the way forward the first step that misses something stops it.
    fn go(&mut self, target: Step, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(fields) = &self.fields {
            let missing = self
                .issues(fields, cx)
                .into_iter()
                .find(|issue| (self.step.at()..target.at()).contains(&step_of(*issue).at()));
            if let Some(issue) = missing {
                self.point_at(issue, window, cx);
                return;
            }
        }
        self.step = target;
        self.tried_next = false;
        cx.notify();
    }

    fn by(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.step.at();
        let next = if back {
            at.checked_sub(1)
        } else {
            Some(at + 1)
        };
        if let Some(step) = next.and_then(|at| Step::ALL.get(at)) {
            self.go(*step, window, cx);
        }
    }

    fn templates(&self, cx: &App) -> Vec<Value> {
        let workspace = self.workspace.read(cx);
        let project = workspace
            .project()
            .map_or("", |project| project.id.as_str());
        catalog::installed(
            &workspace.catalog().items(),
            "agent-template",
            project,
            None,
        )
        .into_iter()
        .cloned()
        .collect()
    }

    fn apply_template(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(fields) = self.fields.clone() else {
            return;
        };
        let patch = match form::template(id) {
            Some(template) => Some(form::template_fields(template)),
            None => {
                let workspace = self.workspace.read(cx);
                let project = workspace
                    .project()
                    .map_or("", |project| project.id.as_str());
                let items = workspace.catalog().items();
                let skills = catalog::installed(&items, "skill", project, None);
                self.templates(cx)
                    .iter()
                    .find(|item| text(item, "id") == id)
                    .and_then(|item| form::marketplace_template_fields(item, &skills))
            }
        };
        if let Some(patch) = patch {
            self.template_applied = true;
            fields.update(cx, |fields, cx| fields.change(patch, cx));
            cx.notify();
        }
    }

    fn generate(&mut self, cx: &mut Context<Self>) {
        let words = self.description.read(cx).value().to_string();
        if let Some(fields) = &self.fields
            && !words.trim().is_empty()
        {
            let draft = form::draft_from_description(&words);
            fields.update(cx, |fields, cx| fields.change(draft, cx));
        }
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        let Some(fields) = &self.fields else { return };
        if self.creating.is_some() || !self.issues(fields, cx).is_empty() {
            return;
        }
        let workspace = self.workspace.read(cx);
        if !workspace.can_edit() {
            return;
        }
        let mut agent = form::create_agent(&form::patch_from_draft(fields.read(cx).values()));
        if let Some(team) = self.team(workspace.doc()) {
            agent["groupId"] = team["id"].clone();
        }
        self.error = None;
        self.creating = Some(text(&agent, "id").to_owned());
        self.workspace.update(cx, |workspace, cx| {
            workspace.edit(move |doc| edits::add_agent(doc, &agent), cx);
            // An earlier save that failed says nothing about this one.
            workspace.retry_save(cx);
        });
        self.follow_save(cx);
        cx.notify();
    }

    /// Opens the new agent once the server has it, or says why it does not.
    fn follow_save(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.creating.clone() else {
            return;
        };
        let workspace = self.workspace.read(cx);
        // An edit that could not be saved also still waits to be saved.
        let failed = workspace.failed_save().cloned();
        if failed.is_none() && workspace.is_saving(cx) {
            return;
        }
        self.creating = None;
        if let Some(error) = failed {
            self.error = Some(if error.is_empty() {
                s::NOT_SAVED.into()
            } else {
                error
            });
            self.workspace.update(cx, |workspace, cx| {
                workspace.edit(move |doc| edits::remove_agent(doc, &id), cx);
            });
            return;
        }
        crate::shell::navigate(Conversation::Agent(id).path(), cx);
    }

    /// Puts the picked agents in the team.
    fn add_picked(&mut self, cx: &mut Context<Self>) {
        let workspace = self.workspace.read(cx);
        if !workspace.can_edit() {
            return;
        }
        let doc = workspace.doc();
        let Some(team) = self.team(doc) else { return };
        let mode = some_text(team, "defaultExecutionMode").map(str::to_owned);
        let mut members = build_members(
            doc,
            text(team, "id"),
            manager_id(team).unwrap_or_default(),
            self.picker.read(cx).members(),
        );
        // A team with an access level set gives it to members added later.
        if let Some(mode) = mode {
            for member in &mut members {
                member["executionMode"] = json!(mode);
                member["followsTeamAccess"] = json!(true);
            }
        }
        self.workspace.update(cx, |workspace, cx| {
            workspace.edit(
                move |doc| {
                    for member in &members {
                        edits::add_agent(doc, member);
                    }
                },
                cx,
            );
        });
        crate::shell::close_modal(cx);
    }

    /// The agents that are in no team, and the button that adds the picked ones.
    fn existing(&self, theme: &Theme, window: &Window, cx: &Context<Self>) -> Div {
        let picked = self.picker.read(cx).members().len();
        let can_edit = self.workspace.read(cx).can_edit();
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(frame::body("add-existing", self.picker.clone(), window))
            .child(
                frame::footer(theme)
                    .justify_end()
                    .child(
                        Button::new("add-cancel")
                            .label(s::CANCEL)
                            .variant(ButtonVariant::GhostMuted)
                            .size(ButtonSize::Sm)
                            .on_click(|_, _, cx| crate::shell::close_modal(cx)),
                    )
                    .child(
                        Button::new("add-members")
                            .label(if picked > 1 {
                                with(s::ADD_AGENTS, "count", &picked.to_string())
                            } else {
                                s::ADD_AGENT.to_owned()
                            })
                            .icon(IconName::Plus)
                            .size(ButtonSize::Sm)
                            .disabled(picked == 0 || !can_edit)
                            .on_click(cx.listener(|this, _, _, cx| this.add_picked(cx))),
                    ),
            )
    }

    fn rail(&self, issues: &[Issue], theme: &Theme, cx: &Context<Self>) -> Vec<AnyElement> {
        let icon = div()
            .mt(px(2.))
            .flex_none()
            .size_8()
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme.sizes.radius_lg)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.background)
            .child(
                Icon::new(IconName::Bot)
                    .size_4()
                    .text_color(theme.colors.primary),
            );
        let mut rail = vec![
            frame::rail_header(
                icon.into_any_element(),
                None,
                s::NEW_AGENT,
                s::NEW_AGENT_HINT,
                theme,
            )
            .into_any_element(),
        ];
        for step in Step::ALL {
            let active = step == self.step;
            let invalid = issues.iter().any(|issue| step_of(*issue) == step);
            let complete = step.at() < self.step.at() && !invalid;
            let (border, words) = if active {
                (theme.colors.primary, theme.colors.primary_foreground)
            } else if invalid {
                (
                    theme.colors.destructive.opacity(0.6),
                    theme.colors.destructive,
                )
            } else if complete {
                (theme.colors.primary.opacity(0.4), theme.colors.primary)
            } else {
                (theme.colors.border, theme.colors.muted_foreground)
            };
            let marker = div()
                .flex_none()
                .size_5()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .border_1()
                .border_color(border)
                .text_color(words)
                .text_size(theme.typography.text_4xs)
                .when(active, |this| this.bg(theme.colors.primary))
                .map(|this| {
                    if invalid {
                        this.child(Icon::new(IconName::TriangleAlert).size_3())
                    } else if complete {
                        this.child(Icon::new(IconName::Check).size_3())
                    } else {
                        this.child((step.at() + 1).to_string())
                    }
                });
            rail.push(
                frame::rail_item(
                    ("agent-step", step.at()),
                    Some(marker.into_any_element()),
                    Some(Icon::new(step.icon()).size(px(14.)).into_any_element()),
                    step.label(),
                    active,
                    theme,
                )
                .on_click(cx.listener(move |this, _, window, cx| this.go(step, window, cx)))
                .into_any_element(),
            );
        }
        rail
    }

    fn basics(
        &mut self,
        fields: &Entity<AgentFields>,
        issues: &[Issue],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::installed(cx).clone();
        let narrow = frame::is_narrow(window);
        let focused = fields.read(cx).is_focused("name", window, cx);
        self.name_touched |= self.name_had_focus && !focused;
        self.name_had_focus = focused;
        let name_error = if issues.contains(&Issue::NameTaken) {
            Some(if self.is_name_deleted(fields, cx) {
                f::NAME_DELETED
            } else {
                taken_words(text(fields.read(cx).values(), "name"))
            })
        } else {
            (issues.contains(&Issue::Name) && (self.name_touched || self.tried_next))
                .then_some(s::NAME_MISSING)
        };
        let no_words = self.description.read(cx).value().trim().is_empty();
        let describe = boxed(&theme)
            .child(caption(s::DESCRIBE_ROLE).font_weight(FontWeight::SEMIBOLD))
            .child(note(s::DESCRIBE_ROLE_DETAIL, &theme))
            .child(
                TextareaField::new("agent-describe", self.description.clone())
                    .height(px(80.))
                    .aria_label(s::DESCRIBE_ROLE),
            )
            .child(
                div().flex().justify_end().child(
                    Button::new("agent-generate")
                        .label(s::GENERATE_DRAFT)
                        .icon(IconName::WandSparkles)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .disabled(no_words)
                        .on_click(cx.listener(|this, _, _, cx| this.generate(cx))),
                ),
            );
        let template = (!self.template_applied).then(|| {
            let options = std::iter::once(SelectOption::new(CUSTOM, s::CUSTOM_CONFIGURATION))
                .chain(
                    form::agent_templates()
                        .map(|template| SelectOption::new(template.id, template.name)),
                )
                .chain(self.templates(cx).iter().map(|item| {
                    SelectOption::new(text(item, "id").to_owned(), text(item, "name").to_owned())
                }))
                .collect();
            let control = self
                .template
                .show(options, CUSTOM, "", window, cx)
                .accessibility_label(s::START_FROM_TEMPLATE);
            field(s::START_FROM_TEMPLATE, None, control, &theme)
        });
        let (face, name, role, description, colors) = fields.update(cx, |fields, cx| {
            let input = fields.line(
                "name",
                f::NAME,
                s::NAME_EXAMPLE,
                name_error.is_some(),
                window,
                cx,
            );
            (
                fields.face("Agent", cx),
                field(f::NAME, None, input, &theme)
                    .children(name_error.map(|words| problem(words, &theme))),
                labelled(
                    f::JOB_TITLE,
                    Some(s::JOB_TITLE_HINT),
                    fields.line(
                        "role",
                        f::JOB_TITLE,
                        f::JOB_TITLE_EXAMPLE,
                        false,
                        window,
                        cx,
                    ),
                    cx,
                ),
                labelled(
                    f::DESCRIPTION,
                    None,
                    fields.line(
                        "description",
                        f::DESCRIPTION,
                        s::DESCRIPTION_EXAMPLE,
                        false,
                        window,
                        cx,
                    ),
                    cx,
                ),
                labelled(
                    f::AGENT_COLOR,
                    None,
                    fields
                        .colors("agent-color", "{color}", false, cx)
                        .into_any_element(),
                    cx,
                ),
            )
        });
        let identity = div()
            .flex()
            .items_start()
            .gap_5()
            .child(div().flex_none().mt_1().child(face))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(columns(narrow, [name.into_any_element(), role]))
                    .child(colors),
            );
        stack()
            .child(identity)
            .child(description)
            .child(describe)
            .children(template)
    }

    fn model(
        &self,
        fields: &Entity<AgentFields>,
        issues: &[Issue],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::installed(cx).clone();
        let providers = self.workspace.read(cx).providers();
        let no_provider = providers.is_empty();
        let no_models = find(
            providers,
            text(fields.read(cx).values(), "providerInstanceId"),
        )
        .is_some_and(|provider| provider.models.is_empty());
        let missing = |issue| self.tried_next && issues.contains(&issue);
        let (no_choice, no_model) = (missing(Issue::Provider), missing(Issue::Model));
        let narrow = frame::is_narrow(window);
        fields.update(cx, |fields, cx| {
            let provider = fields.provider(false, false, s::DEFAULT_PROVIDER, window, cx);
            let model = fields.model(f::CHOOSE_MODEL, false, window, cx);
            let mut parts = vec![
                field(f::PROVIDER, None, provider, &theme)
                    .when(no_choice, |this| {
                        let words = if no_provider {
                            s::NO_PROVIDER
                        } else {
                            s::CHOOSE_PROVIDER
                        };
                        this.child(problem(words, &theme))
                    })
                    .into_any_element(),
                field(f::MODEL, None, model, &theme)
                    .when(no_model, |this| {
                        let words = if no_models {
                            s::NO_MODELS
                        } else {
                            f::CHOOSE_MODEL
                        };
                        this.child(problem(words, &theme))
                    })
                    .into_any_element(),
            ];
            if let Some(effort) = fields.effort(window, cx) {
                parts.push(labelled(f::EFFORT, None, effort, cx));
            }
            let advanced = fields.group(
                "new-agent-advanced-model",
                s::ADVANCED,
                s::ADVANCED_HINT,
                None,
                cx,
                |fields, cx| {
                    let harness = fields.line("harness", f::HARNESS, "", false, window, cx);
                    let worktree =
                        fields.line("worktree", f::WORKTREE, f::WORKTREE_PATH, false, window, cx);
                    vec![
                        labelled(f::HARNESS, None, harness, cx),
                        labelled(f::WORKTREE, None, worktree, cx),
                    ]
                },
            );
            stack().child(columns(narrow, parts)).child(advanced)
        })
    }

    fn skills(&self, fields: &Entity<AgentFields>, window: &Window, cx: &mut Context<Self>) -> Div {
        let narrow = frame::is_narrow(window);
        fields.update(cx, |fields, cx| {
            if let Some(state) = fields.catalog_state(s::LOADING_RESOURCES, cx) {
                return div().child(state);
            }
            div()
                .grid()
                .grid_cols(if narrow { 1 } else { 3 })
                .gap_3()
                .child(fields.capability_rows(Kind::Skills, f::NO_SKILLS, false, cx))
                .child(fields.server_rows(f::MCP_SERVERS, true, cx))
                .child(fields.capability_rows(Kind::Integrations, s::NO_INTEGRATIONS, true, cx))
        })
    }

    fn behaviour(
        &self,
        fields: &Entity<AgentFields>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        fields.update(cx, |fields, cx| {
            let instructions =
                fields.block("instructions", f::INSTRUCTIONS, "", px(128.), window, cx);
            let access = fields.access(None, window, cx);
            let advanced = fields.group(
                "new-agent-advanced-behaviour",
                s::ADVANCED,
                s::ADVANCED_HINT,
                None,
                cx,
                |fields, cx| {
                    let depth = fields.depth(window, cx);
                    vec![labelled(f::DEPTH, None, depth, cx)]
                },
            );
            stack()
                .child(labelled(f::INSTRUCTIONS, None, instructions, cx))
                .child(labelled(f::ACCESS_MODE, None, access, cx))
                .child(advanced)
        })
    }

    fn placement(
        &self,
        fields: &Entity<AgentFields>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::installed(cx).clone();
        let doc = self.workspace.read(cx).doc();
        let team = self.team(doc);
        let group = team.and_then(|team| some_text(team, "id"));
        let team = team.map(|team| text(team, "name").to_owned());
        // Parents stay inside the agent's own world, so names of other teams do not repeat.
        let candidates: Vec<(String, String)> = document::list(doc, "agents")
            .iter()
            .filter(|agent| {
                document::is_visible_agent(doc, agent) && some_text(agent, "groupId") == group
            })
            .map(|agent| (text(agent, "id").to_owned(), text(agent, "name").to_owned()))
            .collect();
        let name = some_text(fields.read(cx).values(), "name")
            .unwrap_or(s::UNNAMED)
            .to_owned();
        let (title, detail, summary) = match &team {
            Some(team) => (
                s::TEAM_MEMBER,
                with(s::JOINS_TEAM, "team", team),
                with(&with(s::WILL_JOIN, "name", &name), "team", team),
            ),
            None => (
                s::STANDALONE,
                s::NOT_IN_TEAM.to_owned(),
                with(s::WILL_STAND_ALONE, "name", &name),
            ),
        };
        let parent = fields.update(cx, |fields, cx| fields.parent(&candidates, window, cx));
        stack()
            .child(
                boxed(&theme)
                    .child(caption(title).font_weight(FontWeight::SEMIBOLD))
                    .child(note(detail, &theme))
                    .child(div().mt_2().child(labelled(f::PARENT, None, parent, cx))),
            )
            .child(
                boxed(&theme)
                    .child(caption(s::SUMMARY).font_weight(FontWeight::SEMIBOLD))
                    .child(note(summary, &theme)),
            )
    }

    /// The steps of a new agent: their list, the open one and its buttons. `head` lies over it.
    fn steps(
        &mut self,
        fields: &Entity<AgentFields>,
        head: Option<Div>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::installed(cx).clone();
        let issues = self.issues(fields, cx);
        let step = match self.step {
            Step::Basics => self.basics(fields, &issues, window, cx),
            Step::Model => self.model(fields, &issues, window, cx),
            Step::Skills => self.skills(fields, window, cx),
            Step::Behaviour => self.behaviour(fields, window, cx),
            Step::Placement => self.placement(fields, window, cx),
        };
        let content = div()
            .children(head)
            .child(frame::body("agent-form", step, window))
            .children(self.footer(&issues, &theme, cx));
        let rail = self.rail(&issues, &theme, cx);
        frame::frame(rail, content, window, &theme)
    }

    fn footer(&self, issues: &[Issue], theme: &Theme, cx: &Context<Self>) -> Vec<AnyElement> {
        let at = self.step.at();
        let last = at + 1 == Step::ALL.len();
        let mut parts = Vec::new();
        if let Some(error) = &self.error {
            parts.push(
                div()
                    .flex_none()
                    .border_t_1()
                    .border_color(theme.colors.destructive.opacity(0.4))
                    .bg(theme.colors.destructive.opacity(0.1))
                    .px_4()
                    .py_2()
                    .child(problem(error.clone(), theme))
                    .into_any_element(),
            );
        }
        if last && !issues.is_empty() {
            let chips = issues.iter().map(|issue| {
                let issue = *issue;
                pressable(("agent-issue", issue as usize), theme)
                    .rounded(theme.sizes.radius_md)
                    .border_color(theme.colors.destructive.opacity(0.4))
                    .bg(theme.colors.destructive.opacity(0.05))
                    .px_2()
                    .py(px(2.))
                    .text_size(theme.typography.text_2xs)
                    .text_color(theme.colors.destructive)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.point_at(issue, window, cx);
                    }))
                    .child(match issue {
                        Issue::Name => s::NAME_ISSUE,
                        Issue::NameTaken => s::NAME_TAKEN_ISSUE,
                        Issue::Provider => s::PROVIDER_ISSUE,
                        Issue::Model => s::MODEL_ISSUE,
                    })
            });
            parts.push(
                div()
                    .flex_none()
                    .border_t_1()
                    .border_color(theme.colors.border)
                    .bg(theme.colors.muted.opacity(0.3))
                    .px_4()
                    .py_2()
                    .child(note(s::BEFORE_SAVE, theme))
                    .child(div().mt_1().flex().flex_wrap().gap(px(6.)).children(chips))
                    .into_any_element(),
            );
        }
        let count = with(
            &with(s::STEP, "current", &(at + 1).to_string()),
            "total",
            &Step::ALL.len().to_string(),
        );
        let row = frame::footer(theme)
            .child(
                Button::new("agent-back")
                    .label(s::BACK)
                    .icon(IconName::ArrowLeft)
                    .variant(ButtonVariant::GhostMuted)
                    .size(ButtonSize::Sm)
                    .disabled(at == 0)
                    .on_click(cx.listener(|this, _, window, cx| this.by(true, window, cx))),
            )
            .child(
                div()
                    .ml_auto()
                    .truncate()
                    .text_size(theme.typography.text_3xs)
                    .text_color(theme.colors.muted_foreground)
                    .child(count),
            );
        let row = if last {
            let creating = self.creating.is_some();
            let can_edit = self.workspace.read(cx).can_edit();
            row.child(
                Button::new("agent-cancel")
                    .label(s::CANCEL)
                    .variant(ButtonVariant::GhostMuted)
                    .size(ButtonSize::Sm)
                    .on_click(|_, _, cx| crate::shell::close_modal(cx)),
            )
            .child(
                Button::new("agent-create")
                    .label(if creating { s::CREATING } else { s::CREATE })
                    .icon(IconName::Check)
                    .size(ButtonSize::Sm)
                    .disabled(creating || !issues.is_empty() || !can_edit)
                    .on_click(cx.listener(|this, _, _, cx| this.create(cx))),
            )
        } else {
            row.child(
                Button::new("agent-next")
                    .label(s::NEXT)
                    .icon(IconName::ArrowRight)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _, window, cx| this.by(false, window, cx))),
            )
        };
        parts.push(row.into_any_element());
        parts
    }
}

fn stack() -> Div {
    div().flex().flex_col().min_w_0().gap_4()
}

fn boxed(theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .rounded(theme.sizes.radius_xl)
        .border_1()
        .border_color(theme.colors.border)
        .bg(theme.colors.muted.opacity(0.2))
        .p_3()
}

/// The button that closes a window over the Agents page.
pub fn close_button(id: &'static str, label: &'static str) -> IconButton {
    IconButton::new(id, IconName::X)
        .label(label)
        .variant(ButtonVariant::Ghost)
        .size(ButtonSize::IconSm)
}

impl Render for CreateAgent {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let close = close_button("agent-close", s::CLOSE)
            .on_click(|_, _, cx| crate::shell::close_modal(cx))
            .into_any_element();
        if let Some(state) = kit::without_workspace(&self.workspace, &theme, cx) {
            let content = div()
                .child(frame::header(s::CREATE_AN_AGENT, None, Some(close), &theme))
                .child(div().flex_1().min_h_0().child(state));
            return frame::frame(Vec::new(), content, window, &theme);
        }
        let fields = self.fields(cx);
        self.adopt_provider(&fields, cx);
        let read_only = !self.workspace.read(cx).can_operate();
        let doc = self.workspace.read(cx).doc();
        let team = self.team(doc).map(|team| text(team, "name").to_owned());
        let makes_new = self.makes_new.unwrap_or_else(|| !has_free_agent(doc));
        let Some(team) = team else {
            let header = frame::header(
                s::CREATE_AN_AGENT,
                Some(self.step.hint().into()),
                Some(close),
                &theme,
            );
            let head = div()
                .flex_none()
                .child(header)
                .when(read_only, |this| this.child(kit::read_only(&theme)));
            return self.steps(&fields, Some(head), window, cx);
        };
        let this = cx.weak_entity();
        let ways = two_ways(
            [s::ADD_EXISTING, s::ADD_NEW],
            makes_new,
            &theme,
            move |makes_new, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.makes_new = Some(makes_new);
                    cx.notify();
                });
            },
        );
        let way = if makes_new {
            self.steps(&fields, None, window, cx)
        } else {
            self.existing(&theme, window, cx)
        };
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .child(frame::header(
                with(s::ADD_TO_TEAM, "team", &team),
                None,
                Some(close),
                &theme,
            ))
            .when(read_only, |this| this.child(kit::read_only(&theme)))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .justify_center()
                    .border_b_1()
                    .border_color(theme.colors.border)
                    .px_4()
                    .py_2()
                    .child(ways.w_full().max_w(px(420.))),
            )
            .child(div().flex_1().min_h_0().flex().child(way))
    }
}
