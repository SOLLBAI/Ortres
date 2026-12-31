//! Who is asked for a review and which labels are on. What is picked goes to the host when the
//! list closes.

mod strings;

use std::collections::VecDeque;
use std::time::Duration;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::Sizable;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::popover::Popover;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use ortres_client::pull_request_reviewers::{
    PullRequestReviewerCandidate, PullRequestReviewerCandidateList, PullRequestReviewerKind,
    ReviewerSearchInput, ReviewerSearchState, ReviewerTruncation, host_reviewer_query,
    reviewer_candidate_view,
};
use ortres_client::pull_request_selection::{
    SelectionDraft, change_batches, is_selected, selection_changes, toggle_selection,
};
use serde_json::{Value, json};

use super::detail::model::{Detail, readable_failure};
use super::detail::parts::{avatar, hinted, icon};
use super::detail::{Loaded, PullRequestScreen, label_color};
use crate::live;
use crate::shell::Shell;
use crate::ui::input::input_state;
use crate::ui::{Button, ButtonSize, ButtonVariant, InputField, InputSize, Spinner, ToastType};
use strings as copy;

pub const SCREEN_ID: &str = "P8";
pub const IMPLEMENTED: bool = true;

/// The pickers open from the summary of the pull request.
pub fn render(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    super::detail::render(shell, window, cx)
}

const SEARCH_DELAY: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerKind {
    Reviewers,
    Labels,
}

impl PickerKind {
    fn label(self) -> &'static str {
        match self {
            Self::Reviewers => copy::REQUEST_REVIEW,
            Self::Labels => copy::CHANGE_LABELS,
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Reviewers => "pull-request-pick-reviewers",
            Self::Labels => "pull-request-pick-labels",
        }
    }
}

/// A person, a team or a label, as a row of the list.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Candidate {
    pub key: String,
    pub name: String,
    pub hint: Option<String>,
    pub color: Option<String>,
    /// What the host has now.
    pub selected: bool,
    /// How the host names it in a write.
    pub payload: Value,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct LabelList {
    labels: Vec<Candidate>,
    truncated: bool,
}

#[derive(Default)]
struct Picker {
    open: bool,
    input: Option<Entity<InputState>>,
    changes: Option<Subscription>,
    query: String,
    draft: SelectionDraft<Candidate>,
    sending: bool,
}

#[derive(Default)]
pub struct Pickers {
    reviewers: Picker,
    labels: Picker,
    people: Loaded<PullRequestReviewerCandidateList>,
    label_list: Loaded<LabelList>,
    /// What the host found for the query it was asked.
    found: Loaded<PullRequestReviewerCandidateList>,
    debounced: String,
    debounce: Option<Task<()>>,
}

/// One write: the change, and what to say when the host refuses it.
struct Change {
    payload: Value,
    failure: String,
}

fn parse_people(value: &Value) -> PullRequestReviewerCandidateList {
    let person = |it: &Value| {
        let text = |key: &str| it.get(key).and_then(Value::as_str).map(str::to_owned);
        Some(PullRequestReviewerCandidate {
            is_bot: it.get("isBot").and_then(Value::as_bool),
            login: text("login")?,
            name: text("name"),
            avatar_url: text("avatarUrl"),
            id: text("id")?,
            kind: if it.get("kind").and_then(Value::as_str) == Some("team") {
                PullRequestReviewerKind::Team
            } else {
                PullRequestReviewerKind::User
            },
            is_requested: it.get("isRequested").and_then(Value::as_bool) == Some(true),
        })
    };
    let (candidates, truncated) = parse_list(value, person);
    PullRequestReviewerCandidateList {
        candidates,
        truncated,
    }
}

fn parse_labels(value: &Value) -> LabelList {
    let (labels, truncated) = parse_list(value, |it| {
        let text = |key: &str| it.get(key).and_then(Value::as_str).map(str::to_owned);
        let name = text("name")?;
        Some(Candidate {
            key: name.clone(),
            hint: text("description").filter(|it| !it.is_empty()),
            color: text("color"),
            selected: it.get("isApplied").and_then(Value::as_bool) == Some(true),
            payload: json!(name),
            name,
        })
    });
    LabelList { labels, truncated }
}

fn parse_list<T>(value: &Value, parse: impl Fn(&Value) -> Option<T>) -> (Vec<T>, bool) {
    let candidates = value
        .get("candidates")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(parse).collect())
        .unwrap_or_default();
    let truncated = value.get("truncated").and_then(Value::as_bool) == Some(true);
    (candidates, truncated)
}

fn person_row(person: &PullRequestReviewerCandidate) -> Candidate {
    let team = person.kind == PullRequestReviewerKind::Team;
    let kind = if team { "team" } else { "user" };
    Candidate {
        key: format!("{kind}:{}", person.id),
        name: person.login.clone(),
        hint: if team {
            Some(copy::TEAM.to_owned())
        } else {
            person.name.clone().filter(|it| *it != person.login)
        },
        color: None,
        selected: person.is_requested,
        payload: json!({ "id": person.id, "kind": kind }),
    }
}

/// The writes that carry out what was picked, at most 25 to a write.
fn changes(kind: PickerKind, draft: &SelectionDraft<Candidate>) -> VecDeque<Change> {
    let picked = selection_changes(draft, |_, item| item.selected);
    let writes = |items: &[Candidate], on: bool, failure: &str| -> Vec<Change> {
        change_batches(items)
            .iter()
            .map(|batch| {
                let names: Vec<_> = batch.iter().map(|it| it.name.as_str()).collect();
                let items: Vec<_> = batch.iter().map(|it| it.payload.clone()).collect();
                Change {
                    payload: match kind {
                        PickerKind::Reviewers => json!({ "reviewers": items, "requested": on }),
                        PickerKind::Labels => json!({ "labels": items, "applied": on }),
                    },
                    failure: failure.replace("{names}", &names.join(", ")),
                }
            })
            .collect()
    };
    match kind {
        PickerKind::Reviewers => writes(&picked.remove, false, copy::NOT_TAKEN_BACK)
            .into_iter()
            .chain(writes(&picked.add, true, copy::NOT_ASKED))
            .collect(),
        // Adding first keeps the row from showing empty between the two writes.
        PickerKind::Labels => writes(&picked.add, true, copy::NOT_PUT_ON)
            .into_iter()
            .chain(writes(&picked.remove, false, copy::NOT_TAKEN_OFF))
            .collect(),
    }
}

impl PullRequestScreen {
    fn picker_state(&mut self, kind: PickerKind) -> &mut Picker {
        match kind {
            PickerKind::Reviewers => &mut self.pickers.reviewers,
            PickerKind::Labels => &mut self.pickers.labels,
        }
    }

    pub(super) fn picker(
        &self,
        kind: PickerKind,
        detail: &Detail,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = self.theme.colors.muted_foreground;
        let (glyph, state, allowed, reason) = match kind {
            PickerKind::Reviewers => (
                AssetIcon::UserPlus,
                &self.pickers.reviewers,
                detail.viewer_permissions.request_reviewers,
                copy::REQUEST_NOT_ALLOWED,
            ),
            PickerKind::Labels => (
                AssetIcon::Tag,
                &self.pickers.labels,
                detail.viewer_permissions.labels != Some(false),
                copy::LABELS_NOT_ALLOWED,
            ),
        };
        if !allowed {
            let glyph = icon(glyph, 14., muted.opacity(0.6));
            return hinted(kind.id(), reason, div().px_1().child(glyph)).into_any_element();
        }
        let screen = cx.entity().downgrade();
        let content = screen.clone();
        let trigger = KitButton::new(kind.id())
            .ghost()
            .xsmall()
            .icon(glyph)
            .loading(state.sending)
            .tooltip(kind.label())
            .accessibility_label(kind.label());
        Popover::new(SharedString::from(format!("{}-list", kind.id())))
            .trigger(trigger)
            .open(state.open)
            .on_open_change(move |open, window, cx| {
                let open = *open;
                let _ = screen.update(cx, |this, cx| {
                    if open {
                        this.open_picker(kind, window, cx);
                    } else {
                        this.close_picker(kind, cx);
                    }
                });
            })
            .content(move |_, _, cx| {
                content
                    .update(cx, |this, cx| this.candidate_list(kind, cx))
                    .unwrap_or_else(|_| Empty.into_any_element())
            })
            .into_any_element()
    }

    fn open_picker(&mut self, kind: PickerKind, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = match kind {
            PickerKind::Reviewers => copy::SEARCH_PEOPLE,
            PickerKind::Labels => copy::SEARCH_LABELS,
        };
        let input = input_state(window, cx, placeholder);
        let changes = cx.subscribe(&input, move |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let query = input.read(cx).value().to_string();
                this.picker_state(kind).query = query;
                if kind == PickerKind::Reviewers {
                    this.search_people(cx);
                }
                cx.notify();
            }
        });
        let field = input.clone();
        // After the popover took the focus for itself.
        window.defer(cx, move |window, cx| {
            field.update(cx, |field, cx| field.focus(window, cx));
        });
        *self.picker_state(kind) = Picker {
            open: true,
            input: Some(input),
            changes: Some(changes),
            ..Picker::default()
        };
        self.pickers.debounced.clear();
        self.load_candidates(kind, cx);
        cx.notify();
    }

    fn load_candidates(&mut self, kind: PickerKind, cx: &mut Context<Self>) {
        let Some(reference) = &self.reference else {
            return;
        };
        let payload = reference.payload();
        match kind {
            PickerKind::Reviewers => {
                let turn = self.pickers.people.start();
                live::call(
                    cx,
                    "pullRequests.reviewerCandidates",
                    payload,
                    move |this, result, cx| {
                        let result = result.map(|value| parse_people(&value));
                        this.pickers.people.finish(turn, result);
                        cx.notify();
                    },
                );
            }
            PickerKind::Labels => {
                let turn = self.pickers.label_list.start();
                live::call(
                    cx,
                    "pullRequests.labelCandidates",
                    payload,
                    move |this, result, cx| {
                        let result = result.map(|value| parse_labels(&value));
                        this.pickers.label_list.finish(turn, result);
                        cx.notify();
                    },
                );
            }
        }
    }

    /// Asks the host for the query once the reader stops typing.
    fn search_people(&mut self, cx: &mut Context<Self>) {
        self.pickers.debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                this.pickers.debounced = this.pickers.reviewers.query.clone();
                this.pickers.found = Loaded::default();
                let query = host_reviewer_query(&this.people_search());
                if let Some((query, reference)) = query.zip(this.reference.as_ref()) {
                    let payload = reference.with(json!({ "query": query }));
                    let asked = this.pickers.debounced.clone();
                    let turn = this.pickers.found.start();
                    live::call(
                        cx,
                        "pullRequests.reviewerCandidates",
                        payload,
                        move |this, result, cx| {
                            if this.pickers.debounced == asked {
                                let result = result.map(|value| parse_people(&value));
                                this.pickers.found.finish(turn, result);
                                cx.notify();
                            }
                        },
                    );
                }
                cx.notify();
            });
        }));
    }

    fn people_search(&self) -> ReviewerSearchInput<'_> {
        ReviewerSearchInput {
            loaded: self.pickers.people.value.as_deref(),
            searchable: self
                .detail
                .value
                .as_ref()
                .is_some_and(|it| it.capabilities.reviewers.search_candidates),
            query: &self.pickers.reviewers.query,
            debounced_query: &self.pickers.debounced,
        }
    }

    /// The rows for the query, whether more are being looked for, and what is missing.
    fn found_people(&self) -> (Vec<Candidate>, bool, Option<String>) {
        let error = self
            .pickers
            .found
            .error
            .as_ref()
            .map(|error| readable_failure(error, ""));
        let view = reviewer_candidate_view(
            &self.people_search(),
            &ReviewerSearchState {
                data: self.pickers.found.value.as_deref(),
                is_pending: self.pickers.found.pending,
                error: error.as_deref(),
            },
        );
        let note = view.truncation.map(|truncation| match truncation {
            ReviewerTruncation::Unsearchable => copy::MORE_PEOPLE.to_owned(),
            ReviewerTruncation::Searchable => copy::MORE_PEOPLE_SEARCH.to_owned(),
            ReviewerTruncation::SearchFailed => copy::PEOPLE_SEARCH_FAILED
                .replace("{error}", view.search_error.as_deref().unwrap_or_default()),
            ReviewerTruncation::SearchTruncated => copy::MORE_PEOPLE_MATCH.to_owned(),
        });
        let rows = view.candidates.iter().map(person_row).collect();
        (rows, view.search_pending, note)
    }

    fn found_labels(&self) -> (Vec<Candidate>, bool, Option<String>) {
        let Some(list) = &self.pickers.label_list.value else {
            return (Vec::new(), false, None);
        };
        let query = self.pickers.labels.query.trim().to_lowercase();
        let rows = list
            .labels
            .iter()
            .filter(|label| label.name.to_lowercase().contains(&query))
            .cloned()
            .collect();
        let note = list.truncated.then(|| copy::MORE_LABELS.to_owned());
        (rows, false, note)
    }

    fn candidate_list(&mut self, kind: PickerKind, cx: &mut Context<Self>) -> AnyElement {
        let muted = self.theme.colors.muted_foreground;
        let (state, loading, error, texts, (rows, searching, note)) = match kind {
            PickerKind::Reviewers => (
                &self.pickers.reviewers,
                self.pickers.people.value.is_none(),
                self.pickers.people.error.as_ref(),
                [copy::NOBODY, copy::NO_PERSON_MATCHES, copy::PEOPLE_NOT_READ],
                self.found_people(),
            ),
            PickerKind::Labels => (
                &self.pickers.labels,
                self.pickers.label_list.value.is_none(),
                self.pickers.label_list.error.as_ref(),
                [
                    copy::NO_LABELS,
                    copy::NO_LABEL_MATCHES,
                    copy::LABELS_NOT_READ,
                ],
                self.found_labels(),
            ),
        };
        let [empty, no_match, not_read] = texts;
        let quiet = |text: String| {
            div()
                .px_2()
                .py_2()
                .text_xs()
                .text_color(muted)
                .child(text)
                .into_any_element()
        };
        let body = if let Some(error) = error.filter(|_| loading) {
            let reason = readable_failure(error, "");
            quiet(format!("{not_read} {reason}").trim_end().to_owned())
        } else if loading || searching {
            div()
                .id("pull-request-candidates-loading")
                .aria_label(copy::LOADING)
                .p_2()
                .child(Spinner::new("pull-request-candidates-spinner"))
                .into_any_element()
        } else if rows.is_empty() {
            let text = if state.query.trim().is_empty() {
                empty
            } else {
                no_match
            };
            quiet(text.to_owned())
        } else {
            let draft = state.draft.clone();
            let theme = self.theme.clone();
            let mark = match kind {
                PickerKind::Reviewers => copy::ALREADY_ASKED,
                PickerKind::Labels => copy::APPLIED,
            };
            let screen = cx.entity().downgrade();
            let height = px(28. * rows.len().min(9) as f32);
            uniform_list(
                "pull-request-candidates",
                rows.len(),
                move |range: std::ops::Range<usize>, _: &mut Window, _: &mut App| {
                    range
                        .filter_map(|index| rows.get(index))
                        .map(|row| {
                            let selected = is_selected(&draft, &row.key, row.selected);
                            let lead = match kind {
                                PickerKind::Labels => div()
                                    .size(px(8.))
                                    .rounded_full()
                                    .bg(label_color(row.color.as_deref()).unwrap_or(muted)),
                                PickerKind::Reviewers => {
                                    let actor = super::detail::model::Actor {
                                        login: row.name.clone(),
                                        ..Default::default()
                                    };
                                    avatar(&theme, Some(&actor), 18.)
                                }
                            };
                            let (screen, item) = (screen.clone(), row.clone());
                            let label = if selected {
                                format!("{}, {mark}", row.name)
                            } else {
                                row.name.clone()
                            };
                            div()
                                .h(px(28.))
                                .w_full()
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_2()
                                .text_xs()
                                .child(lead)
                                .child(
                                    Button::new(format!("candidate-{}", row.key))
                                        .label(row.name.clone())
                                        .aria_label(label)
                                        .size(ButtonSize::Xs)
                                        .variant(ButtonVariant::Ghost)
                                        .on_click(move |_, _, cx| {
                                            let _ = screen.update(cx, |this, cx| {
                                                let state = this.picker_state(kind);
                                                state.draft = toggle_selection(
                                                    &state.draft,
                                                    &item.key,
                                                    item.clone(),
                                                    item.selected,
                                                );
                                                cx.notify();
                                            });
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(muted)
                                        .children(row.hint.clone()),
                                )
                                .when(selected, |line| {
                                    let color = theme.colors.foreground;
                                    line.child(icon(AssetIcon::Check, 14., color))
                                })
                        })
                        .collect::<Vec<_>>()
                },
            )
            .h(height)
            .into_any_element()
        };
        div()
            .w(px(300.))
            .flex()
            .flex_col()
            .gap_2()
            .children(state.input.clone().map(|input| {
                InputField::new(format!("{}-search", kind.id()), input)
                    .size(InputSize::Sm)
                    .aria_label(match kind {
                        PickerKind::Reviewers => copy::SEARCH_PEOPLE,
                        PickerKind::Labels => copy::SEARCH_LABELS,
                    })
            }))
            .child(body)
            .children(note.map(quiet))
            .into_any_element()
    }

    fn close_picker(&mut self, kind: PickerKind, cx: &mut Context<Self>) {
        let state = self.picker_state(kind);
        state.open = false;
        state.input = None;
        state.changes = None;
        state.query.clear();
        let draft = std::mem::take(&mut state.draft);
        let changes = changes(kind, &draft);
        if !changes.is_empty() {
            state.sending = true;
            self.send_changes(kind, changes, cx);
        }
        cx.notify();
    }

    /// One write after the other, so the host sees them in order.
    fn send_changes(
        &mut self,
        kind: PickerKind,
        mut changes: VecDeque<Change>,
        cx: &mut Context<Self>,
    ) {
        let next = changes.pop_front().zip(self.reference.as_ref());
        let Some((change, reference)) = next else {
            self.picker_state(kind).sending = false;
            self.load(cx);
            return;
        };
        let (method, hint) = match kind {
            PickerKind::Reviewers => ("pullRequests.requestReviewers", copy::ASK_REFUSED),
            PickerKind::Labels => ("pullRequests.setLabels", copy::LABELS_REFUSED),
        };
        let payload = reference.with(change.payload);
        live::call(cx, method, payload, move |this, result, cx| {
            if let Err(error) = result {
                let reason = readable_failure(&error, hint);
                this.toast(ToastType::Error, change.failure, Some(reason), cx);
            }
            this.send_changes(kind, changes, cx);
        });
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
