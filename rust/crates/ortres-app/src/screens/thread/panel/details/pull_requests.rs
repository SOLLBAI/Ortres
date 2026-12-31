//! The pull requests of a thread with their checks and next step (`ThreadDetailsPrRows.tsx`,
//! `ThreadDetailsPrRow.tsx`).

use std::collections::HashMap;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Icon, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::request_rules::{self as rules, Checks, Step};
use super::{row, strings};
use crate::live::commands::{Question, ask, dispatch, notify, notify_failure};
use crate::live::{self, Live};
use crate::screens::thread::git::checkout::Checkout;
use crate::screens::thread::git::place::Place;
use crate::screens::thread::git::rules::Term;
use crate::screens::thread::page::{PanelTab, ThreadContext, ThreadEvent};
use crate::screens::thread::panel::browser::open_link;
use crate::screens::thread::panel::tabs::pull_request_tab;
use crate::theme::{self, Theme};
use crate::ui::{
    Button, ButtonSize, ButtonVariant, IconButton, InlineButton, Spinner, SpinnerSize, Tooltip,
};

/// `pullRequestChecksRefreshIntervalMs` while something runs.
const CHECKS_EVERY: Duration = Duration::from_secs(45);
/// The rest of a request changes less, so it is read again after this many reads of its checks.
const CHECKS_PER_DETAIL: u32 = 13;

#[derive(Default)]
struct Loaded {
    detail: Option<Value>,
    asked: bool,
    /// The host has no checks for it, so asking again finds none.
    without_checks: bool,
    pending: Option<Step>,
}

pub struct PullRequests {
    context: Entity<ThreadContext>,
    checkout: Option<Entity<Checkout>>,
    project_id: Option<String>,
    links: Vec<Value>,
    loaded: HashMap<String, Loaded>,
    expanded: bool,
    recorded: bool,
    ticks: u32,
    _clock: Task<()>,
}

impl PullRequests {
    pub fn new(context: Entity<ThreadContext>, cx: &mut Context<Self>) -> Self {
        let clock = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CHECKS_EVERY).await;
                if this.update(cx, Self::tick).is_err() {
                    return;
                }
            }
        });
        Self {
            context,
            checkout: None,
            project_id: None,
            links: Vec::new(),
            loaded: HashMap::new(),
            expanded: false,
            recorded: false,
            ticks: 0,
            _clock: clock,
        }
    }

    /// Shows recorded requests, for pictures and tests.
    pub fn record(&mut self, links: &[Value], details: &[Value]) {
        self.recorded = true;
        self.expanded = true;
        self.links = rules::ordered(links);
        for detail in details {
            let loaded = Loaded {
                detail: Some(detail.clone()),
                ..Loaded::default()
            };
            self.loaded.insert(rules::key(detail), loaded);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.links.is_empty()
    }

    /// Takes in what the thread is linked to now.
    pub fn follow(
        &mut self,
        place: &Place,
        checkout: Option<Entity<Checkout>>,
        cx: &mut Context<Self>,
    ) {
        if self.recorded {
            return;
        }
        self.checkout = checkout;
        self.project_id = place.project.as_ref().map(|row| row.id().to_owned());
        let links = place
            .thread
            .as_ref()
            .and_then(|thread| thread.get("pullRequests")?.as_array())
            .map_or(&[][..], Vec::as_slice);
        let mut links = rules::ordered(links);
        if links.is_empty() {
            links.extend(self.branch_request(place, cx));
        }
        if links != self.links {
            self.links = links;
            cx.notify();
        }
        self.load(cx);
    }

    /// The request found for the branch when none is linked.
    fn branch_request(&self, place: &Place, cx: &App) -> Option<Value> {
        let thread = place.thread.as_ref()?;
        if let Some(found) = thread.get("branchPullRequest").filter(|it| it.is_object()) {
            return Some(found.clone());
        }
        let status = self.checkout.as_ref()?.read(cx).status()?;
        let request = status.remote.pr?;
        let identity = place.project.as_ref()?.get("repositoryIdentity")?;
        let repository = ortres_client::composer_pull_requests::repository_selector(identity)?;
        Some(json!({
            "repository": repository,
            "number": request.number,
            "url": request.url,
            "snapshot": {
                "title": request.title,
                "state": request.state,
                "isDraft": request.is_draft,
            },
        }))
    }

    fn shown(&self) -> &[Value] {
        let count = if self.expanded { self.links.len() } else { 1 };
        self.links.get(..count).unwrap_or(&self.links)
    }

    fn reference(&self, link: &Value) -> Option<Value> {
        let mut reference = json!({
            "projectId": self.project_id.as_ref()?,
            "repository": link["repository"],
            "number": link["number"],
        });
        if link["host"].is_string() {
            reference["host"] = link["host"].clone();
        }
        Some(reference)
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let shown = self.shown().to_vec();
        for link in shown {
            let loaded = self.loaded.entry(rules::key(&link)).or_default();
            if !loaded.asked {
                loaded.asked = true;
                self.read(&link, cx);
            }
        }
    }

    fn read(&self, link: &Value, cx: &mut Context<Self>) {
        let Some(mut request) = self.reference(link) else {
            return;
        };
        request["allowStale"] = json!(false);
        let key = rules::key(link);
        live::call(
            cx,
            "pullRequests.detail",
            request,
            move |this, answer, cx| {
                // Without an answer the row keeps what the thread's own link says.
                if let (Ok(detail), Some(loaded)) = (answer, this.loaded.get_mut(&key)) {
                    loaded.detail = Some(detail);
                    cx.notify();
                }
            },
        );
    }

    fn read_checks(&self, link: &Value, cx: &mut Context<Self>) {
        let Some(request) = self.reference(link) else {
            return;
        };
        let key = rules::key(link);
        live::call(
            cx,
            "pullRequests.checks",
            request,
            move |this, answer, cx| {
                let (Ok(answer), Some(loaded)) = (answer, this.loaded.get_mut(&key)) else {
                    return;
                };
                if answer.is_null() {
                    loaded.without_checks = true;
                } else if let Some(detail) = &mut loaded.detail {
                    detail["checks"] = answer["checks"].clone();
                    if detail["state"] != "merged" {
                        detail["state"] = answer["state"].clone();
                    }
                    cx.notify();
                }
            },
        );
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        self.ticks = self.ticks.wrapping_add(1);
        let config = Live::get(cx).and_then(Live::server_config);
        let reads_checks = config.is_some_and(|config| {
            config.pointer("/environment/capabilities/pullRequestChecks")
                == Some(&Value::Bool(true))
        });
        for link in self.shown().to_vec() {
            let Some(loaded) = self.loaded.get(&rules::key(&link)) else {
                continue;
            };
            let state = loaded.detail.as_ref().map(|detail| &detail["state"]);
            if state.is_some_and(|state| state != "open") {
                continue;
            }
            if self.ticks.is_multiple_of(CHECKS_PER_DETAIL) {
                self.read(&link, cx);
            } else if reads_checks && !loaded.without_checks {
                self.read_checks(&link, cx);
            }
        }
    }

    fn term(detail: &Value) -> Term {
        detail["provider"]
            .as_str()
            .map_or(Term::PullRequest, Term::of)
    }

    fn method(&self, detail: &Value, cx: &App) -> String {
        let config = Live::get(cx).and_then(Live::server_config);
        let settings = config
            .as_ref()
            .and_then(|it| it.get("settings")?.as_object());
        let project = settings.map(|settings| {
            let resolve = ortres_shared::project_settings::resolve_project_settings;
            resolve(settings, self.project_id.as_deref(), None, None)
        });
        let wanted = project.and_then(|project| {
            let method = project.settings.get("pullRequestMergeMethod")?.as_str()?;
            Some(method.to_owned())
        });
        rules::merge_method(detail, wanted.as_deref())
    }

    fn take_step(&mut self, link: &Value, step: Step, window: &mut Window, cx: &mut Context<Self>) {
        let key = rules::key(link);
        let detail = self.loaded.get(&key).and_then(|it| it.detail.clone());
        let Some(detail) = detail else {
            return;
        };
        let term = Self::term(&detail);
        let prompt = match step {
            Step::Resolve => rules::resolve_prompt(&detail, term),
            Step::Fix => rules::fix_prompt(&detail, term),
            Step::Ready => return self.run(link.clone(), step, None, &detail, window, cx),
            Step::Merge => {
                let method = self.method(&detail, cx);
                let question = Question {
                    title: term.fill(strings::MERGE_TITLE).into(),
                    description: strings::MERGE_DETAIL
                        .replace("{number}", &detail["number"].to_string())
                        .replace("{method}", &method)
                        .into(),
                    confirm: strings::MERGE.into(),
                    destructive: false,
                };
                let (view, link) = (cx.weak_entity(), link.clone());
                ask(window, cx, question, move |window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        let method = Some(method.clone());
                        this.run(link.clone(), step, method, &detail, window, cx);
                    });
                });
                return;
            }
        };
        self.context
            .update(cx, |_, cx| cx.emit(ThreadEvent::InsertText(prompt)));
        let note = Notification::success(strings::ADDED_DETAIL).title(strings::ADDED);
        window.push_notification(note, cx);
    }

    fn run(
        &mut self,
        link: Value,
        step: Step,
        method: Option<String>,
        detail: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = rules::key(&link);
        let (Some(mut request), Some(loaded)) = (self.reference(&link), self.loaded.get_mut(&key))
        else {
            return;
        };
        if loaded.pending.is_some() {
            return;
        }
        loaded.pending = Some(step);
        cx.notify();
        request["action"] = json!(if step == Step::Merge {
            "merge"
        } else {
            "ready"
        });
        if let Some(method) = method {
            request["mergeMethod"] = json!(method);
            // The head the question was asked about, not one pushed since.
            if detail["headSha"].is_string() {
                request["expectedHeadSha"] = detail["headSha"].clone();
            }
        }
        let (term, handle) = (Self::term(detail), window.window_handle());
        live::call(
            cx,
            "pullRequests.runAction",
            request,
            move |this: &mut Self, answer, cx| {
                if let Some(loaded) = this.loaded.get_mut(&key) {
                    loaded.pending = None;
                }
                let (done, failed) = if step == Step::Merge {
                    (strings::MERGE_REQUESTED, strings::MERGE_FAILED)
                } else {
                    (strings::MARKED_READY, strings::READY_FAILED)
                };
                match answer {
                    Ok(_) => notify(handle, Notification::success(done), cx),
                    Err(error) => notify_failure(handle, term.fill(failed), &error, cx),
                }
                // A refused merge usually means that the row is out of date.
                this.read(&link, cx);
                cx.notify();
            },
        );
    }

    fn stop_watching(&self, link: &Value, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread_id) = self.context.read(cx).thread_id() else {
            return;
        };
        let command = json!({
            "type": "thread.pull-request.watch",
            "threadId": thread_id,
            "host": link["host"],
            "repository": link["repository"],
            "number": link["number"],
            "watching": false,
        });
        let handle = window.window_handle();
        dispatch(cx, command, move |_, answer, cx| {
            if let Err(error) = answer {
                notify_failure(handle, strings::STOP_WATCHING_FAILED, &error, cx);
            }
        });
    }

    fn render_request(
        &self,
        index: usize,
        link: &Value,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loaded = self.loaded.get(&rules::key(link));
        let detail = loaded.and_then(|loaded| loaded.detail.as_ref());
        let source = detail.unwrap_or(&link["snapshot"]);
        let is_draft = source["isDraft"] == Value::Bool(true);
        let state = rules::state(source["state"].as_str(), is_draft);
        let number = &link["number"];
        let title = source["title"].as_str().unwrap_or_default().trim();
        let label = if title.is_empty() {
            format!("#{number}")
        } else {
            format!("#{number}: {title}")
        };
        let term = detail.map_or(Term::PullRequest, Self::term);
        let mut name = term.long().to_owned();
        if let Some(first) = name.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        let name = format!("{name} #{number}, {state}: {title}");
        let (glyph, tone) = state_icon(state, theme);
        let icon = Icon::new(glyph).size(px(16.)).text_color(tone);
        let watched = link["watch"].is_object() && source["state"].as_str() != Some("merged");
        let watched = watched && source["state"].as_str() != Some("closed");
        let step = detail.and_then(rules::next_step);
        let pending = loaded.and_then(|loaded| loaded.pending);
        let conflicting = detail.is_some_and(rules::is_conflicting);
        let checks = detail.filter(|_| !conflicting && !is_draft);
        let checks = checks.and_then(|detail| Some((detail, rules::shown_checks(detail)?)));
        let hint = detail.map_or(label.clone(), |detail| hint(detail, state));
        let full = checks.is_some() || step.is_some() || watched;
        let text = if full && detail.is_some() {
            title.to_owned()
        } else {
            label
        };
        let open = {
            let link = link.clone();
            cx.listener(move |this, _: &ClickEvent, _, cx| {
                open_request(&this.context, this.project_id.as_deref(), &link, cx)
            })
        };
        let watch = watched.then(|| {
            let link = link.clone();
            IconButton::new(format!("request-watch-{index}"), IconName::Eye)
                .label(strings::STOP_WATCHING.replace("{number}", &number.to_string()))
                .tooltip(strings::WATCHING)
                .variant(ButtonVariant::GhostMuted)
                .size(ButtonSize::IconXs)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.stop_watching(&link, window, cx);
                }))
        });
        let id = SharedString::from(format!("request-{index}"));
        let two_parts = full && detail.is_some();
        let head = if two_parts {
            row::title(id, name, icon, text, theme)
        } else {
            row::button(id, name, row::content(icon, text, theme))
        }
        .tooltip(hint)
        .on_click(open);
        if !two_parts {
            return h_flex()
                .w_full()
                .child(div().flex_1().min_w_0().child(head))
                .children(watch)
                .into_any_element();
        }
        v_flex()
            .w_full()
            .pb_1p5()
            .child(head)
            .child(
                h_flex()
                    .h_5()
                    .w_full()
                    .min_w_0()
                    .gap_0p5()
                    .pl_9()
                    .pr_2p5()
                    .text_xs()
                    .text_color(theme.colors.muted_foreground)
                    .child(div().mr_1().flex_shrink_0().child(format!("#{number}")))
                    .children(checks.map(|(detail, state)| {
                        render_checks(index, detail, state, self.context.clone(), theme)
                    }))
                    .children(watch)
                    .child(div().flex_1())
                    .children(pending.or(step).map(|step| {
                        self.render_step(index, link, step, pending.is_some(), term, detail, cx)
                    })),
            )
            .into_any_element()
    }

    #[expect(clippy::too_many_arguments, reason = "all of it is one row's data")]
    fn render_step(
        &self,
        index: usize,
        link: &Value,
        step: Step,
        pending: bool,
        term: Term,
        detail: Option<&Value>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (label, hint) = match step {
            Step::Resolve => (strings::RESOLVE, strings::RESOLVE_HINT.to_owned()),
            Step::Fix => (strings::FIX, strings::FIX_HINT.to_owned()),
            Step::Ready if pending => (strings::MARKING, term.fill(strings::READY_HINT)),
            Step::Ready => (strings::READY, term.fill(strings::READY_HINT)),
            Step::Merge => {
                let method = detail.map_or_else(String::new, |detail| self.method(detail, cx));
                let hint = term.fill(strings::MERGE_HINT).replace("{method}", &method);
                let label = if pending {
                    strings::MERGING
                } else {
                    strings::MERGE
                };
                (label, hint)
            }
        };
        let destructive = matches!(step, Step::Resolve | Step::Fix);
        let link = link.clone();
        Button::new(format!("request-step-{index}"))
            .label(label)
            .tooltip(hint)
            .size(ButtonSize::Xs)
            .variant(if destructive {
                ButtonVariant::DestructiveOutline
            } else {
                ButtonVariant::Secondary
            })
            .disabled(pending)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.take_step(&link, step, window, cx);
            }))
    }
}

/// `useOpenPrLink`: the pull request page, or the browser when the user wants that.
pub(in crate::screens::thread::panel) fn open_request(
    context: &Entity<ThreadContext>,
    project_id: Option<&str>,
    link: &Value,
    cx: &mut App,
) {
    let in_app = Live::get(cx).is_none_or(|live| {
        live.preferences().values()["pullRequestLinksOpenInApp"] != Value::Bool(false)
    });
    let environment = context.read(cx).environment_id().map(str::to_owned);
    match (project_id, environment) {
        (Some(project), Some(environment)) if in_app => {
            // A thread is beside the list, so the page opens in its right panel.
            if let Some(tab) = request_tab(project, &environment, link) {
                context.update(cx, |_, cx| cx.emit(ThreadEvent::OpenPanel(tab)));
            }
        }
        _ => open_link(link["url"].as_str().unwrap_or_default(), Some(context), cx),
    }
}

/// The right panel's tab for a linked pull request.
pub(in crate::screens::thread::panel) fn request_tab(
    project: &str,
    environment: &str,
    link: &Value,
) -> Option<PanelTab> {
    let encode = crate::shell::sidebar::encode;
    let mut query = format!(
        "repository={}&number={}&selectedProjectId={}&selectedEnvironmentId={}",
        encode(link["repository"].as_str().unwrap_or_default()),
        link["number"],
        encode(project),
        encode(environment),
    );
    if let Some(host) = link["host"].as_str() {
        query.push_str(&format!("&selectedHost={}", encode(host)));
    }
    pull_request_tab(&query)
}

/// `PULL_REQUEST_STATE_PRESENTATION`
pub(in crate::screens::thread::panel) fn state_icon(
    state: &str,
    theme: &Theme,
) -> (IconName, Hsla) {
    match state {
        "draft" => (IconName::GitPullRequestDraft, theme.colors.muted_foreground),
        "closed" => (
            IconName::GitPullRequestClosed,
            theme.colors.error_foreground,
        ),
        "merged" => (
            IconName::GitMerge,
            theme::github_alert_colors(theme, "important").1,
        ),
        _ => (IconName::GitPullRequest, theme.colors.success_foreground),
    }
}

/// What the row's tooltip lists line by line.
fn hint(detail: &Value, state: &str) -> String {
    let text = |name: &str| detail[name].as_str().unwrap_or_default();
    let mut state = state.to_owned();
    if let Some(first) = state.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    let files = detail["changedFiles"].as_u64().unwrap_or_default();
    let mut lines = vec![
        format!("{} #{}", text("title"), detail["number"]),
        state,
        format!("{} ← {}", text("baseBranch"), text("headBranch")),
    ];
    if detail["state"] == "open" && rules::classify(detail) != Checks::None {
        lines.push(rules::describe(detail));
    }
    if detail["isDraft"] == Value::Bool(true) && rules::is_conflicting(detail) {
        lines.push(format!("Merge conflicts with {}", text("baseBranch")));
    }
    lines.push(format!(
        "{files} {} +{} -{}",
        if files == 1 { "file" } else { "files" },
        detail["additions"],
        detail["deletions"]
    ));
    lines.join("\n")
}

fn checks_icon(state: Checks, theme: &Theme) -> Icon {
    let (name, tone) = match state {
        Checks::Failing => (IconName::CircleX, theme.colors.destructive),
        Checks::Pending => (IconName::CircleDot, theme.colors.warning_foreground),
        _ => (IconName::CircleCheck, theme.colors.success_foreground),
    };
    Icon::new(name).size(px(14.)).text_color(tone)
}

fn check_icon(index: usize, status: &str, theme: &Theme) -> AnyElement {
    let muted = theme.colors.muted_foreground.opacity(0.7);
    let (name, tone) = match status {
        "pending" => {
            return Spinner::new(format!("check-{index}"))
                .size(SpinnerSize::Xs)
                .into_any_element();
        }
        "action-required" => (IconName::CircleDot, theme.colors.warning_foreground),
        "success" => (IconName::CircleCheck, theme.colors.success_foreground),
        "failure" => (IconName::CircleX, theme.colors.destructive),
        "cancelled" => (IconName::OctagonX, muted),
        "skipped" => (IconName::CircleSlash, muted),
        _ => (IconName::CircleDashed, muted),
    };
    Icon::new(name)
        .size(px(14.))
        .text_color(tone)
        .into_any_element()
}

/// `PullRequestChecksPopover`
fn render_checks(
    index: usize,
    detail: &Value,
    state: Checks,
    context: Entity<ThreadContext>,
    theme: &Theme,
) -> impl IntoElement {
    let summary = rules::describe(detail);
    let sorted = rules::sorted_checks(detail);
    let name = strings::OPEN_CHECKS.replace("{summary}", &summary);
    let content = h_flex()
        .gap_1()
        .child(checks_icon(state, theme))
        .children(rules::count_label(detail));
    Popover::new(SharedString::from(format!("request-checks-{index}")))
        .trigger(
            KitButton::new("checks")
                .ghost()
                .xsmall()
                .accessibility_label(name)
                .child(content),
        )
        .content(move |_, _, cx| {
            let theme = Theme::installed(cx);
            let muted = theme.colors.muted_foreground;
            v_flex()
                .w(px(320.))
                .gap_2()
                .text_xs()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(rules::checks_title(state)),
                )
                .child(div().text_color(muted).child(summary.clone()))
                .child(
                    v_flex()
                        .id("checks-list")
                        .max_h(px(256.))
                        .overflow_y_scroll()
                        .gap_1()
                        .children(sorted.iter().enumerate().map(|(index, check)| {
                            let name = check["name"].as_str().unwrap_or_default().to_owned();
                            let about = check["description"].as_str().unwrap_or(&name).to_owned();
                            let status = check["status"].as_str().unwrap_or_default();
                            let url = check["url"].as_str().map(str::to_owned);
                            h_flex()
                                .id(index)
                                .gap_2()
                                .min_w_0()
                                .tooltip(move |window, cx| {
                                    Tooltip::new(about.clone()).build(window, cx)
                                })
                                .child(check_icon(index, status, theme))
                                .child(div().flex_1().min_w_0().truncate().child(name))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_color(muted)
                                        .child(rules::check_label(check)),
                                )
                                .children(url.map(|url| {
                                    InlineButton::new(
                                        format!("check-details-{index}"),
                                        strings::DETAILS,
                                    )
                                    .on_click({
                                        let context = context.clone();
                                        move |_, _, cx| open_link(&url, Some(&context), cx)
                                    })
                                }))
                        })),
                )
        })
}

impl Render for PullRequests {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let shown = self.shown().to_vec();
        let remaining = self.links.len().saturating_sub(1);
        let expanded = self.expanded;
        v_flex()
            .w_full()
            .children(
                shown
                    .iter()
                    .enumerate()
                    .map(|(index, link)| self.render_request(index, link, &theme, cx))
                    .collect::<Vec<_>>(),
            )
            .when(remaining > 0, |list| {
                list.child(
                    row::show_more("requests-more", expanded, remaining, &theme).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.expanded = !this.expanded;
                            this.load(cx);
                            cx.notify();
                        }),
                    ),
                )
            })
    }
}
