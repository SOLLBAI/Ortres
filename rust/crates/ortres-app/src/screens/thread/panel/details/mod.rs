//! The thread details: the folder and branch a thread works in, its pull requests and issues,
//! its servers, automations and related threads, and what it has used.

pub(super) mod issues;
pub mod items;
mod open_in;
pub use open_in::{open_favorite, preferred_editor};
pub(super) mod pull_requests;
pub(super) mod request_rules;
pub mod row;
mod strings;
#[cfg(test)]
mod tests;
mod usage;
pub mod usage_rules;

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _};
use gpui_kit::component::{Disableable as _, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use self::issues::Issues;
use self::items::{Item, is_shown};
use self::pull_requests::PullRequests;
use self::usage_rules::{UsageRow, context_row, context_use, last_request_row, limit_rows};
use super::{related, servers};
use crate::live::commands::{now_ms, twelve_hour};
use crate::live::{self, Live};
use crate::screens::thread::git;
use crate::screens::thread::git::actions::GitActions;
use crate::screens::thread::git::bar::{BranchBar, Shows};
use crate::screens::thread::git::checkout::Checkout;
use crate::screens::thread::git::place::Place;
use crate::screens::thread::git::rules::{Status, Totals, changes};
use crate::screens::thread::page::{PanelTab, ThreadContext, ThreadEvent};
use crate::screens::thread::scripts;
use crate::theme::Theme;

pub const SCREEN_ID: &str = "C12";
pub const IMPLEMENTED: bool = true;

/// The details are a part of the thread page, so their address shows that page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

/// This part of the thread page (`thread/page.rs`).
pub fn part(context: &Entity<ThreadContext>, window: &mut Window, cx: &mut App) -> Option<AnyView> {
    let context = context.clone();
    Some(cx.new(|cx| DetailsView::new(context, window, cx)).into())
}

pub struct DetailsView {
    context: Entity<ThreadContext>,
    place: Place,
    checkout: Option<Entity<Checkout>>,
    workspace: Entity<BranchBar>,
    branch: Entity<BranchBar>,
    actions: Entity<GitActions>,
    requests: Entity<PullRequests>,
    issues: Entity<Issues>,
    scripts: AnyView,
    servers: AnyView,
    related: AnyView,
    totals: Option<Totals>,
    /// The status that [`Self::totals`] was asked for.
    counted: Option<Status>,
    last_request: Option<Value>,
    /// The latest task list in the current turn.
    tasks: Option<Vec<TaskStep>>,
    /// The run that [`Self::last_request`] was asked for.
    measured: Option<String>,
    preferences: Value,
    scroll: ScrollHandle,
    /// The floating card of the page, which is as high as what it says.
    card: bool,
    _checkout: Option<Subscription>,
    _context: Subscription,
}

impl DetailsView {
    pub fn new(
        context: Entity<ThreadContext>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let changed = cx.observe(&context, |this, _, cx| this.follow(cx));
        let mut this = Self {
            workspace: cx.new(|cx| BranchBar::new(context.clone(), Shows::WorkspaceRow, cx)),
            branch: cx.new(|cx| BranchBar::new(context.clone(), Shows::BranchRow, cx)),
            actions: cx.new(|cx| GitActions::new(context.clone(), cx)),
            requests: cx.new(|cx| PullRequests::new(context.clone(), cx)),
            issues: cx.new(|_| Issues::new()),
            scripts: scripts::row(&context, window, cx),
            servers: servers::section(&context, cx),
            related: related::section(&context, window, cx),
            context,
            place: Place::default(),
            checkout: None,
            totals: None,
            counted: None,
            last_request: None,
            tasks: None,
            measured: None,
            preferences: Value::Null,
            scroll: ScrollHandle::new(),
            card: false,
            _checkout: None,
            _context: changed,
        };
        this.follow(cx);
        this
    }

    pub fn as_card(mut self) -> Self {
        self.card = true;
        self
    }

    /// Whether there is a project or a folder to say anything about.
    pub fn has_project(&self) -> bool {
        self.place.project.is_some()
    }

    /// The details of the recorded thread, for pictures.
    pub fn recorded(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let recorded: Value =
            serde_json::from_str(include_str!("fixture.json")).unwrap_or_default();
        let bar = git::recorded();
        let context =
            cx.new(|cx| ThreadContext::new(&crate::shell::route::Route::parse("/new"), cx));
        let place = git::recorded_place(&bar);
        let status = serde_json::from_value(bar["status"].clone()).unwrap_or_default();
        let cwd = place.cwd().unwrap_or_default().to_owned();
        let checkout = cx.new(|_| Checkout::recorded(&cwd, status));
        let mut this = Self::new(context.clone(), window, cx);
        let bar = |shows, cx: &mut Context<Self>| {
            let (context, place, checkout) = (context.clone(), place.clone(), checkout.clone());
            cx.new(|cx| BranchBar::recorded(context, place, checkout, shows, cx))
        };
        this.workspace = bar(Shows::WorkspaceRow, cx);
        this.branch = bar(Shows::BranchRow, cx);
        this.actions = cx.new(|cx| GitActions::recorded(context.clone(), checkout.clone(), cx));
        let list = |name: &str| recorded[name].as_array().cloned().unwrap_or_default();
        this.requests.update(cx, |it, _| {
            it.record(&list("pullRequests"), &list("details"))
        });
        this.issues.update(cx, |it, _| it.record(&list("issues")));
        this.scripts = scripts::recorded(cx);
        this.servers = servers::recorded(cx);
        this.related = related::recorded(window, cx);
        this.place = place;
        this.totals = Some(Totals {
            added: 1_284,
            removed: 96,
            base: Some("main".to_owned()),
        });
        this.checkout = Some(checkout);
        this.last_request = Some(recorded["lastRequest"].clone());
        this.preferences = json!({ "threadDetailsUsageEnabled": true, "recorded": recorded });
        this
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        self.preferences = items::preferences(cx);
        self.place = Place::read(self.context.read(cx), cx);
        self.tasks = current_task_steps(&self.context, cx);
        let cwd = self.place.cwd().filter(|_| !self.place.is_scratch());
        let shown = self
            .checkout
            .as_ref()
            .map(|it| it.read(cx).cwd().to_owned());
        if shown.as_deref() != cwd {
            self.checkout = cwd.map(|cwd| Checkout::of(cwd, cx));
            self.totals = None;
            self.counted = None;
            self._checkout = self.checkout.as_ref().map(|checkout| {
                cx.observe(checkout, |this, _, cx| {
                    this.count_changes(cx);
                    this.pass_on(cx);
                    cx.notify();
                })
            });
        }
        self.count_changes(cx);
        self.pass_on(cx);
        self.measure(cx);
        cx.notify();
    }

    fn pass_on(&self, cx: &mut Context<Self>) {
        let (place, checkout) = (&self.place, &self.checkout);
        self.requests.update(cx, |requests, cx| {
            requests.follow(place, checkout.clone(), cx);
        });
        self.issues
            .update(cx, |issues, cx| issues.follow(place, cx));
    }

    /// `resolveChangesTotals`: asks for the exact numbers, and shows those of the status until
    /// they are here.
    fn count_changes(&mut self, cx: &mut Context<Self>) {
        let status = self.checkout.as_ref().and_then(|it| it.read(cx).status());
        let Some(status) = status.filter(|status| status.local.is_repo) else {
            return;
        };
        if self.counted.as_ref().map(|held| &held.local) == Some(&status.local) {
            return;
        }
        self.totals = Some(changes(&status));
        self.counted = Some(status);
        let Some(cwd) = self.place.cwd().map(str::to_owned) else {
            return;
        };
        let ignore = self.preferences["diffIgnoreWhitespace"]
            .as_bool()
            .unwrap_or(true);
        let request = json!({
            "cwd": cwd,
            "ignoreWhitespace": ignore,
            "metadataOnly": true,
            "sourceKind": "branch-range",
        });
        let asked = self.counted.clone();
        live::call(
            cx,
            "review.getDiffPreview",
            request,
            move |this: &mut Self, answer, cx| {
                let totals = answer.ok().as_ref().and_then(preview_totals);
                if let Some(totals) = totals.filter(|_| this.counted == asked) {
                    this.totals = Some(totals);
                    cx.notify();
                }
            },
        );
    }

    fn measure(&mut self, cx: &mut Context<Self>) {
        let Some(thread) = &self.place.thread else {
            return;
        };
        let config = Live::get(cx).and_then(Live::server_config);
        let has_servers = config.is_some_and(|config| {
            let servers = config.pointer("/settings/inferenceServers");
            servers
                .and_then(Value::as_object)
                .is_some_and(|all| !all.is_empty())
        });
        if !has_servers || !is_shown(Item::Context, &self.preferences) {
            return;
        }
        let run = thread.str("latestRunId").unwrap_or_default().to_owned();
        let now = format!("{}/{run}/{}", thread.id(), self.place.is_running());
        if self.measured.as_ref() == Some(&now) {
            return;
        }
        self.measured = Some(now);
        let request = json!({ "threadId": thread.id() });
        live::call(
            cx,
            "server.getThreadInferenceRequest",
            request,
            |this, answer, cx| {
                this.last_request = answer
                    .ok()
                    .map(|answer| answer["last"].clone())
                    .filter(Value::is_object);
                cx.notify();
            },
        );
    }

    fn shows(&self, item: Item) -> bool {
        is_shown(item, &self.preferences)
    }

    fn render_workspace(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let cwd = self.place.cwd().map(str::to_owned);
        let open_in = cwd.filter(|_| self.shows(Item::OpenIn));
        let (workspace, scripts) = (self.shows(Item::Environment), self.shows(Item::Scripts));
        if !workspace && !scripts && open_in.is_none() {
            return None;
        }
        Some(
            row::section("details-workspace", strings::WORKSPACE, None, false, theme)
                .when(workspace, |section| section.child(self.workspace.clone()))
                .children(open_in.map(|cwd| open_in::render(&cwd, theme, cx)))
                .when(scripts, |section| section.child(self.scripts.clone()))
                .into_any_element(),
        )
    }

    fn render_changes(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let totals = self.totals.as_ref()?;
        let base = match &totals.base {
            Some(base) => strings::VERSUS.replace("{ref}", base),
            None => strings::UNCOMMITTED.to_owned(),
        };
        let muted = theme.colors.muted_foreground;
        let number = |sign: &str, count: u64, tone: Hsla| {
            div()
                .text_color(if count > 0 { tone } else { muted })
                .child(format!("{sign}{}", usage_rules::grouped(count as f64)))
        };
        // The base takes the room between the label and the counts, and is cut where it ends.
        let content = h_flex()
            .w_full()
            .min_w_0()
            .gap_2p5()
            .text_size(rems(row::ROW_TEXT))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.colors.foreground.opacity(0.8))
            .child(row::icon(IconName::FileDiff, theme))
            .child(div().flex_shrink_0().child(strings::CHANGES))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::NORMAL)
                    .text_color(muted)
                    .child(base.clone()),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_2()
                    .font_family(theme.typography.code_font_family.clone())
                    .child(number("+", totals.added, theme.diff.addition_foreground))
                    .child(number("-", totals.removed, theme.diff.deletion_foreground)),
            );
        let name = format!(
            "{} {base} +{} -{}",
            strings::CHANGES,
            totals.added,
            totals.removed
        );
        Some(
            row::button("details-changes", name, content)
                .disabled(self.context.read(cx).work_id().is_none())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.context.update(cx, |_, cx| {
                        cx.emit(ThreadEvent::OpenPanel(PanelTab::Changes));
                    });
                }))
                .into_any_element(),
        )
    }

    fn render_version_control(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let local = self.checkout.as_ref().and_then(|it| it.read(cx).local());
        let (is_repo, has_status) = (local.is_some_and(|it| it.is_repo), local.is_some());
        let branch = is_repo && self.shows(Item::Branch);
        let linked = self.shows(Item::Branch);
        let requests = linked && !self.requests.read(cx).is_empty();
        let issues = linked && !self.issues.read(cx).is_empty();
        let actions = has_status && self.shows(Item::GitActions);
        let changes = (is_repo && self.shows(Item::Changes))
            .then(|| self.render_changes(theme, cx))
            .flatten();
        if !branch && !requests && !issues && !actions && changes.is_none() {
            return None;
        }
        Some(
            row::section("details-git", strings::VERSION_CONTROL, None, true, theme)
                .when(branch, |section| section.child(self.branch.clone()))
                .when(requests, |section| section.child(self.requests.clone()))
                .when(issues, |section| section.child(self.issues.clone()))
                .when(actions, |section| section.child(self.actions.clone()))
                .children(changes)
                .into_any_element(),
        )
    }

    /// The limits of the account this thread uses.
    fn limits(&self, now_ms: i64, twelve_hour: bool, cx: &App) -> Vec<UsageRow> {
        let recorded = &self.preferences["recorded"]["limits"];
        if recorded.is_object() {
            return limit_rows(recorded, now_ms, twelve_hour);
        }
        let thread = self.place.thread.as_ref();
        let instance = thread.and_then(|thread| {
            let selection = thread.get("modelSelection")?;
            selection.get("instanceId")?.as_str()
        });
        let config = Live::get(cx).and_then(Live::server_config);
        let (Some(instance), Some(config)) = (instance, config) else {
            return Vec::new();
        };
        let providers = config["providers"].as_array().into_iter().flatten();
        let limits = providers
            .filter(|provider| provider["instanceId"] == instance)
            .map(|provider| &provider["usageLimits"])
            .find(|limits| limits.is_object());
        limits.map_or_else(Vec::new, |limits| limit_rows(limits, now_ms, twelve_hour))
    }

    fn context_rows(&self, cx: &App) -> Vec<UsageRow> {
        let state = self
            .context
            .read(cx)
            .timeline()
            .map(|timeline| timeline.state());
        let recorded = &self.preferences["recorded"]["usage"];
        if recorded.is_object() {
            let turn = json!({ "id": "recorded", "tokenUsage": recorded });
            let usage = context_use(None, &[ortres_client::store::Row::from(turn)], &[]);
            return usage.map(context_row).into_iter().collect();
        }
        let usage = state
            .as_ref()
            .and_then(|state| state.projection.as_ref())
            .and_then(|projection| {
                let active = projection.thread.str("activeProviderThreadId");
                let threads = &projection.provider_threads;
                let active = threads.iter().find(|row| Some(row.id()) == active);
                let items = &projection.visible_turn_items;
                context_use(active, &projection.provider_turns, items)
            });
        usage.map(context_row).into_iter().collect()
    }

    fn render_agent_tasks(&self, theme: &Theme) -> Option<AnyElement> {
        let tasks = self
            .tasks
            .as_ref()
            .filter(|_| self.shows(Item::AgentTasks))?;
        if tasks.is_empty() {
            return None;
        }
        let rows = tasks.iter().map(|step| {
            let (icon, color) = match step.status.as_str() {
                "completed" => (IconName::CircleCheck, theme.colors.muted_foreground),
                "running" => (IconName::CircleDot, theme.colors.foreground),
                _ => (IconName::CircleDot, theme.colors.muted_foreground),
            };
            h_flex()
                .gap_2()
                .items_start()
                .child(Icon::new(icon).size_3p5().text_color(color).flex_none())
                .child(div().min_w_0().text_color(color).child(step.text.clone()))
        });
        Some(
            row::section(
                "details-agent-tasks",
                strings::AGENT_TASKS,
                None,
                true,
                theme,
            )
            .child(v_flex().px_2().py_1p5().gap_1p5().children(rows))
            .into_any_element(),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TaskStep {
    pub status: String,
    pub text: String,
}

fn current_task_steps(context: &Entity<ThreadContext>, cx: &App) -> Option<Vec<TaskStep>> {
    let state = context
        .read(cx)
        .timeline()
        .map(|timeline| timeline.state())?;
    latest_task_steps(state.projection.as_ref()?)
}

pub(super) fn latest_task_steps(
    projection: &ortres_client::store::ThreadProjection,
) -> Option<Vec<TaskStep>> {
    let latest_run = projection
        .thread
        .str("latestRunId")
        .map(str::to_owned)
        .or_else(|| {
            projection
                .runs
                .iter()
                .max_by_key(|run| run.get("ordinal").and_then(Value::as_i64).unwrap_or(0))
                .map(|run| run.id().to_owned())
        });
    let item = projection
        .visible_turn_items
        .iter()
        .rev()
        .filter(|visible| visible.visibility == ortres_client::store::RowVisibility::Local)
        .map(|visible| &visible.item)
        .find(|item| {
            item.str("type") == Some("todo_list")
                && latest_run
                    .as_deref()
                    .is_none_or(|run| item.str("runId").is_none_or(|item_run| item_run == run))
        })?;
    let steps: Vec<TaskStep> = item
        .get("steps")?
        .as_array()?
        .iter()
        .filter_map(|step| {
            let text = step["text"].as_str()?.trim();
            if text.is_empty() {
                return None;
            }
            Some(TaskStep {
                status: step["status"].as_str().unwrap_or("pending").to_owned(),
                text: text.to_owned(),
            })
        })
        .collect();
    (!steps.is_empty()).then_some(steps)
}

/// The totals of `review.getDiffPreview`, when it lists the files.
fn preview_totals(preview: &Value) -> Option<Totals> {
    let sources = preview["sources"].as_array()?;
    let source = sources
        .iter()
        .find(|source| source["kind"] == "branch-range")?;
    let files = source["files"].as_array()?;
    let sum = |key: &str| files.iter().filter_map(|file| file[key].as_u64()).sum();
    Some(Totals {
        added: sum("additions"),
        removed: sum("deletions"),
        base: source["baseRef"].as_str().map(str::to_owned),
    })
}

impl Render for DetailsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let now = now_ms();
        let twelve = twelve_hour(&self.preferences);
        let is_thread = self.place.thread.is_some();
        let limits = if self.shows(Item::Usage) {
            self.limits(now, twelve, cx)
        } else {
            Vec::new()
        };
        let context = if self.shows(Item::Context) {
            self.context_rows(cx)
        } else {
            Vec::new()
        };
        let last = self
            .last_request
            .as_ref()
            .filter(|_| self.shows(Item::Context));
        let last = last.map(|last| {
            let config = Live::get(cx).and_then(Live::server_config);
            last_request_row(last, |id| {
                let path = format!("/settings/inferenceServers/{id}/displayName");
                let name = config.as_ref().and_then(|it| it.pointer(&path)?.as_str());
                name.unwrap_or(id).to_owned()
            })
        });
        let has_related = [Item::Automations, Item::Lineage, Item::SideChats]
            .into_iter()
            .any(|item| self.shows(item));
        let choose = items::ITEMS.iter().all(|(item, _, _)| !self.shows(*item));
        let part = |id: &'static str, name: &'static str, rows: Vec<UsageRow>| {
            (!rows.is_empty()).then(|| {
                row::section(id, name, None, true, &theme).child(usage::render(id, rows, &theme))
            })
        };
        let usage = part("details-usage", strings::USAGE_LIMITS, limits);
        let context = part("details-context", strings::CONTEXT_WINDOW, context);
        let last = part(
            "details-last-request",
            strings::LAST_REQUEST,
            last.into_iter().collect(),
        );
        let workspace = self.render_workspace(&theme, cx);
        let version_control = self.render_version_control(&theme, cx);
        let tasks = self.render_agent_tasks(&theme);
        let scroll = self.scroll.clone();
        v_flex()
            .id("thread-details")
            .map(|list| {
                if self.card {
                    list.w_full()
                } else {
                    list.size_full().overflow_y_scroll().track_scroll(&scroll)
                }
            })
            .text_color(theme.colors.foreground)
            .children(workspace)
            .children(version_control)
            .children(tasks)
            .when(is_thread && self.shows(Item::Servers), |list| {
                list.child(self.servers.clone())
            })
            .when(is_thread && has_related, |list| {
                list.child(self.related.clone())
            })
            .children(usage)
            .children(context)
            .children(last)
            .when(choose, |list| {
                let content = row::content(
                    row::icon(IconName::SlidersHorizontal, &theme),
                    strings::CHOOSE,
                    &theme,
                );
                list.child(
                    div().p_2().child(
                        row::button("details-choose", strings::CHOOSE, content)
                            .dropdown_menu(|menu, _, cx| items::menu(menu, cx)),
                    ),
                )
            })
            .context_menu(|menu, _, cx| items::menu(menu, cx))
    }
}
