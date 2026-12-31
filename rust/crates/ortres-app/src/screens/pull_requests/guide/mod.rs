//! The review guide: a tour of the change an agent wrote, one stop at a time.

mod strings;

use std::collections::HashSet;
use std::time::Duration;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use serde::Deserialize;
use serde_json::Value;

use super::detail::model::{Detail, counted, readable_failure};
use super::detail::parts::icon;
use super::detail::{Loaded, PullRequestScreen, decode};
use crate::live;
use crate::shell::Shell;
use crate::ui::{
    Alert, AlertVariant, Badge, BadgeSize, BadgeVariant, Button, ButtonSize, ButtonVariant,
    IconButton, Spinner, ToastType,
};
use strings as copy;

pub const SCREEN_ID: &str = "P7";
pub const IMPLEMENTED: bool = true;

/// The guide is a tab of the pull request.
pub fn render(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    super::detail::render(shell, window, cx)
}

const POLL: Duration = Duration::from_secs(5);
/// From this window width the list of stops stands beside the stop.
const RAIL_FROM: f32 = 1150.;

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
struct Answer {
    guide: Option<Written>,
    run: Option<Run>,
    current_head_sha: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
struct Run {
    #[serde(rename = "_tag")]
    tag: String,
    head_sha: String,
    detail: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
struct Written {
    head_sha: String,
    stops: Vec<Stop>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
struct Stop {
    title: String,
    summary: String,
    attention: Option<Attention>,
    excerpts: Vec<Excerpt>,
    files: Vec<File>,
    notes: Vec<Note>,
    questions: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct Attention {
    kind: String,
    note: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct Excerpt {
    path: String,
    start: u64,
    end: u64,
    caption: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct File {
    path: String,
    note: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct Note {
    path: String,
    line: u64,
    title: String,
    body: String,
}

impl Stop {
    fn file_count(&self) -> usize {
        let paths: HashSet<_> = self
            .excerpts
            .iter()
            .map(|it| &it.path)
            .chain(self.files.iter().map(|it| &it.path))
            .collect();
        paths.len()
    }

    /// The files no excerpt already names.
    fn other_files(&self) -> Vec<&File> {
        self.files
            .iter()
            .filter(|file| self.excerpts.iter().all(|it| it.path != file.path))
            .collect()
    }
}

/// `A`, `B`, … and numbers past `Z`.
fn marker(index: usize) -> String {
    u8::try_from(index)
        .ok()
        .filter(|index| *index < 26)
        .map_or_else(
            || (index + 1).to_string(),
            |index| char::from(b'A' + index).to_string(),
        )
}

#[derive(Default)]
pub struct Guide {
    pub(super) enabled: bool,
    pub(super) can_write: bool,
    read: Loaded<Answer>,
    starting: bool,
    /// A run the reader waits for, to be told how it ended.
    watching: bool,
    position: usize,
    seen: HashSet<usize>,
    stops_open: bool,
    focus: Option<FocusHandle>,
    poll: Option<Task<()>>,
}

impl Guide {
    pub(super) fn set_recorded(&mut self, value: &Value) {
        if let Ok(answer) = serde_json::from_value(value.clone()) {
            self.read = Loaded::known(answer);
            self.can_write = true;
            self.seen.insert(0);
            self.position = 1;
        }
    }

    fn run(&self) -> Option<&Run> {
        self.read.value.as_ref()?.run.as_ref()
    }

    pub(super) fn is_running(&self) -> bool {
        self.starting || self.run().is_some_and(|run| run.tag == "Running")
    }

    fn written(&self) -> Option<&Written> {
        self.read.value.as_ref()?.guide.as_ref()
    }

    pub(super) fn is_written(&self) -> bool {
        self.written().is_some()
    }

    /// Why the last run failed, while the change it failed on is still the newest.
    fn failure(&self) -> Option<&str> {
        let run = self.run().filter(|run| run.tag == "Failed")?;
        let head = self.read.value.as_ref()?.current_head_sha.as_deref();
        (head == Some(run.head_sha.as_str())).then_some(run.detail.as_str())
    }

    fn is_stale(&self) -> bool {
        let head = self
            .read
            .value
            .as_ref()
            .and_then(|it| it.current_head_sha.as_ref());
        self.written()
            .zip(head)
            .is_some_and(|(guide, head)| guide.head_sha != *head)
    }

    fn take(&mut self, answer: Answer) {
        let old = self.written().map(|it| it.head_sha.clone());
        if answer.guide.as_ref().map(|it| it.head_sha.clone()) != old {
            self.position = 0;
            self.seen.clear();
        }
        self.read.value = Some(std::sync::Arc::new(answer));
        self.read.error = None;
    }

    fn step(&mut self, forward: bool) {
        let last = self
            .written()
            .map_or(0, |it| it.stops.len().saturating_sub(1));
        let next = if forward {
            (self.position + 1).min(last)
        } else {
            self.position.saturating_sub(1)
        };
        self.go_to(next);
    }

    fn go_to(&mut self, next: usize) {
        if next > self.position {
            self.seen.insert(self.position);
        }
        self.position = next;
        self.stops_open = false;
    }
}

impl PullRequestScreen {
    pub(super) fn load_guide(&mut self, cx: &mut Context<Self>) {
        let Some(reference) = &self.reference else {
            return;
        };
        let payload = reference.payload();
        let turn = self.guide.read.start();
        live::call(
            cx,
            "pullRequests.reviewGuide",
            payload,
            move |this, result, cx| {
                let result =
                    result.and_then(|value| decode::<Answer>("pullRequests.reviewGuide", value));
                let answer = match result {
                    Ok(answer) => answer,
                    Err(error) => {
                        this.guide.read.finish(turn, Err(error));
                        cx.notify();
                        return;
                    }
                };
                // Keeps the place in the tour when the same guide comes back.
                this.guide.read.pending = false;
                this.guide.take(answer);
                this.watch_guide(cx);
                cx.notify();
            },
        );
    }

    /// Looks again while a guide is being written, and says how it ended.
    fn watch_guide(&mut self, cx: &mut Context<Self>) {
        self.guide.poll = None;
        if self.guide.is_running() {
            self.guide.watching = true;
            self.guide.poll = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(POLL).await;
                let _ = this.update(cx, |this, cx| this.load_guide(cx));
            }));
        } else if std::mem::take(&mut self.guide.watching) {
            let title = self.detail.value.as_ref().map(|it| it.title.clone());
            if self.guide.failure().is_some() {
                self.toast(ToastType::Error, copy::FAILED, title, cx);
            } else {
                self.toast(ToastType::Success, copy::READY, title, cx);
            }
        }
    }

    pub(super) fn write_guide(&mut self, cx: &mut Context<Self>) {
        let Some(reference) = &self.reference else {
            return;
        };
        if self.guide.is_running() {
            return;
        }
        let payload = reference.payload();
        self.guide.starting = true;
        live::call(
            cx,
            "pullRequests.generateReviewGuide",
            payload,
            |this, result, cx| {
                this.guide.starting = false;
                match result
                    .and_then(|value| decode::<Answer>("pullRequests.generateReviewGuide", value))
                {
                    Ok(answer) => {
                        this.guide.watching = true;
                        this.guide.take(answer);
                        this.watch_guide(cx);
                    }
                    Err(error) => {
                        let reason = readable_failure(&error, copy::FAILURE_HINT);
                        this.toast(ToastType::Error, copy::NOT_STARTED, Some(reason), cx);
                    }
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn write_button(
        &self,
        label: &'static str,
        size: ButtonSize,
        cx: &mut Context<Self>,
    ) -> Option<Button> {
        let running = self.guide.is_running();
        self.guide.can_write.then(|| {
            Button::new("pull-request-write-guide")
                .label(if running { copy::READING } else { label })
                .icon(AssetIcon::ScrollText)
                .size(size)
                .variant(ButtonVariant::Outline)
                .loading(running)
                .disabled(running || !self.connected)
                .on_click(cx.listener(|this, _, _, cx| this.write_guide(cx)))
        })
    }

    fn failure_details(&self, detail: &str, cx: &mut Context<Self>) -> AnyElement {
        const KEY: &str = "guide-failure";
        let open = self.is_unfolded(KEY, false);
        let colors = &self.theme.colors;
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap_2()
            .max_w(px(560.))
            .child(
                Button::new("pull-request-guide-failure")
                    .label(copy::TECHNICAL_DETAILS)
                    .icon(if open {
                        AssetIcon::ChevronDown
                    } else {
                        AssetIcon::ChevronRight
                    })
                    .size(ButtonSize::Xs)
                    .variant(ButtonVariant::GhostMuted)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_fold(KEY, cx))),
            )
            .when(open, |shell| {
                shell.child(
                    div()
                        .id("pull-request-guide-failure-text")
                        .max_h(px(160.))
                        .overflow_y_scroll()
                        .p_3()
                        .rounded(self.theme.sizes.radius_lg)
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.muted.opacity(0.4))
                        .text_xs()
                        .font_family(self.theme.typography.code_font_family.clone())
                        .child(detail.to_owned()),
                )
            })
            .into_any_element()
    }

    fn no_guide(&self, cx: &mut Context<Self>) -> AnyElement {
        let guide = &self.guide;
        if guide.read.value.is_none() && guide.read.error.is_none() {
            return div()
                .id("pull-request-guide-loading")
                .aria_label(copy::LOADING)
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(Spinner::new("pull-request-guide-spinner"))
                .into_any_element();
        }
        let failure = guide.failure();
        let (title, hint) = if guide.is_running() {
            (copy::WRITING, copy::WRITING_HINT.to_owned())
        } else if failure.is_some() {
            (copy::NOT_WRITTEN, copy::FAILURE_HINT.to_owned())
        } else {
            let hint = match &guide.read.error {
                Some(error) => readable_failure(error, copy::NONE_HINT),
                None => copy::NONE_HINT.to_owned(),
            };
            (copy::NONE_YET, hint)
        };
        let label = if failure.is_some() {
            copy::TRY_AGAIN
        } else {
            copy::WRITE
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .p_4()
            .text_center()
            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
            .child(
                div()
                    .max_w(px(448.))
                    .text_xs()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(hint),
            )
            .children(self.write_button(label, ButtonSize::Sm, cx))
            .children(
                failure
                    .filter(|_| !guide.is_running())
                    .map(|detail| self.failure_details(detail, cx)),
            )
            .into_any_element()
    }

    fn guide_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let guide = &self.guide;
        let failure = guide.failure();
        let (variant, text) = if guide.is_running() {
            (AlertVariant::Info, copy::REWRITING)
        } else if failure.is_some() {
            (AlertVariant::Warning, copy::NOT_REWRITTEN)
        } else if guide.is_stale() {
            (AlertVariant::Warning, copy::STALE)
        } else {
            return None;
        };
        let mut alert = Alert::new("pull-request-guide-state")
            .variant(variant)
            .description(text);
        if !guide.is_running()
            && let Some(button) = self.write_button(copy::REWRITE, ButtonSize::Xs, cx)
        {
            alert = alert.action(button);
        }
        let details = failure
            .filter(|_| !guide.is_running())
            .map(|detail| self.failure_details(detail, cx));
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(alert)
                .children(details)
                .into_any_element(),
        )
    }

    pub(super) fn guide_tab(
        &mut self,
        detail: &Detail,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(answer) = self
            .guide
            .read
            .value
            .clone()
            .filter(|it| it.guide.is_some())
        else {
            return self.no_guide(cx);
        };
        let stops = answer
            .guide
            .as_ref()
            .map(|guide| guide.stops.as_slice())
            .unwrap_or_default();
        let focus = self
            .guide
            .focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        let position = self.guide.position.min(stops.len().saturating_sub(1));
        let wide = window.viewport_size().width >= px(RAIL_FROM);
        let main = match stops.get(position) {
            Some(stop) => self.guide_stop(stop, stops, position, wide, detail, cx),
            None => div()
                .text_sm()
                .text_color(self.theme.colors.muted_foreground)
                .child(copy::NO_STOPS)
                .into_any_element(),
        };
        div()
            // A new stop starts at its top.
            .id(("pull-request-guide", position))
            .track_focus(&focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let stroke = &event.keystroke;
                let forward = match stroke.key.as_str() {
                    "j" => true,
                    "k" => false,
                    _ => return,
                };
                if stroke.modifiers.modified() {
                    return;
                }
                this.guide.step(forward);
                if let Some(focus) = &this.guide.focus {
                    focus.focus(window, cx);
                }
                cx.notify();
            }))
            .size_full()
            .overflow_y_scroll()
            .flex()
            .items_start()
            .gap_6()
            .p_4()
            .when(wide && !stops.is_empty(), |shell| {
                shell.child(
                    div()
                        .flex_none()
                        .w(px(256.))
                        .child(self.guide_rail(stops, position, cx)),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .children(self.guide_banner(cx))
                    .child(main)
                    .pb(px(56.)),
            )
            .into_any_element()
    }

    fn guide_rail(&self, stops: &[Stop], position: usize, cx: &mut Context<Self>) -> AnyElement {
        let colors = &self.theme.colors;
        let read = copy::READ
            .replace("{read}", &self.guide.seen.len().to_string())
            .replace("{total}", &stops.len().to_string());
        let rows = stops.iter().enumerate().map(|(index, stop)| {
            let seen = self.guide.seen.contains(&index);
            let files = match stop.file_count() {
                0 => copy::NO_CODE.to_owned(),
                count => counted(count as u64, "file", "files"),
            };
            let bullet = div()
                .flex_none()
                .size(px(20.))
                .rounded_full()
                .border_1()
                .border_color(colors.border)
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(10.))
                .text_color(colors.muted_foreground)
                .child(if seen {
                    icon(AssetIcon::Check, 12., colors.success_foreground).into_any_element()
                } else {
                    (index + 1).to_string().into_any_element()
                });
            let name = if seen {
                let number = (index + 1).to_string();
                format!(
                    "{}: {}",
                    copy::STOP_READ.replace("{number}", &number),
                    stop.title
                )
            } else {
                stop.title.clone()
            };
            div()
                .id(("pull-request-guide-stop", index))
                .role(Role::Button)
                .aria_label(name)
                .tab_index(0)
                .flex()
                .items_start()
                .gap_2()
                .px_2()
                .py_1()
                .rounded(self.theme.sizes.radius_md)
                .border_1()
                .border_color(colors.transparent)
                .cursor_pointer()
                .when(index == position, |row| row.bg(colors.accent))
                .hover(|row| row.bg(colors.accent.opacity(0.5)))
                .focus_visible(|row| row.border_color(colors.ring))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.guide.go_to(index);
                    cx.notify();
                }))
                .child(bullet)
                .child(
                    div()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .text_sm()
                        .child(stop.title.clone())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .when(stop.attention.is_some(), |line| {
                                    line.child(
                                        Badge::new(
                                            format!("guide-attention-{index}"),
                                            copy::LOOK_CLOSELY,
                                        )
                                        .variant(BadgeVariant::Warning)
                                        .size(BadgeSize::Sm),
                                    )
                                })
                                .child(files),
                        ),
                )
        });
        div()
            .id("pull-request-guide-rail")
            .aria_label(copy::TOUR)
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .pb_2()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child(read),
            )
            .children(rows)
            .into_any_element()
    }

    fn guide_text(&self, id: String, text: &str, detail: &Detail) -> Option<AnyElement> {
        (!text.trim().is_empty()).then(|| self.markdown(id, text, detail).into_any_element())
    }

    fn guide_stop(
        &self,
        stop: &Stop,
        stops: &[Stop],
        position: usize,
        wide: bool,
        detail: &Detail,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = &self.theme.colors;
        let muted = colors.muted_foreground;
        let code = self.theme.typography.code_font_family.clone();
        let counter = copy::STOP
            .replace("{number}", &(position + 1).to_string())
            .replace("{total}", &stops.len().to_string());
        let step = |id: &'static str, label: &'static str, name: AssetIcon, forward: bool| {
            IconButton::new(id, Icon::new(name))
                .label(label)
                .tooltip(label)
                .size(ButtonSize::IconXs)
                .variant(ButtonVariant::Outline)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.guide.step(forward);
                    cx.notify();
                }))
        };
        let heading = |text: &'static str| {
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(muted)
                .child(text)
        };
        let open = self.guide.stops_open;
        let counter = if wide {
            div()
                .text_xs()
                .text_color(muted)
                .child(counter)
                .into_any_element()
        } else {
            Button::new("pull-request-guide-stops")
                .label(counter)
                .icon(if open {
                    AssetIcon::ChevronDown
                } else {
                    AssetIcon::ChevronRight
                })
                .size(ButtonSize::Xs)
                .variant(ButtonVariant::GhostMuted)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.guide.stops_open = !this.guide.stops_open;
                    cx.notify();
                }))
                .into_any_element()
        };
        let mut page = div()
            .flex()
            .flex_col()
            .gap_5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(counter)
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .child(
                                step(
                                    "pull-request-guide-previous",
                                    copy::PREVIOUS,
                                    AssetIcon::ChevronUp,
                                    false,
                                )
                                .disabled(position == 0),
                            )
                            .child(
                                step(
                                    "pull-request-guide-next",
                                    copy::NEXT,
                                    AssetIcon::ChevronDown,
                                    true,
                                )
                                .disabled(position + 1 >= stops.len()),
                            ),
                    ),
            )
            .when(!wide && open, |page| {
                page.child(self.guide_rail(stops, position, cx))
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .max_w(px(960.))
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(stop.title.clone()),
                    )
                    .children(
                        self.guide_text(format!("guide-{position}-summary"), &stop.summary, detail)
                            .map(|text| div().text_sm().text_color(muted).child(text)),
                    ),
            );
        if let Some(attention) = &stop.attention {
            page = page.child(
                div()
                    .flex()
                    .gap_2()
                    .p_3()
                    .rounded(self.theme.sizes.radius_lg)
                    .border_1()
                    .border_color(colors.border)
                    .text_sm()
                    .child(icon(AssetIcon::Eye, 16., muted))
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(copy::attention(&attention.kind)),
                            )
                            .children(self.guide_text(
                                format!("guide-{position}-attention"),
                                &attention.note,
                                detail,
                            )),
                    ),
            );
        }
        let place = |text: String| div().truncate().font_family(code.clone()).child(text);
        let box_ = || {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .px_3()
                .py_2()
                .rounded(self.theme.sizes.radius_lg)
                .border_1()
                .border_color(colors.border)
                .text_xs()
        };
        page = page.children(stop.excerpts.iter().map(|excerpt| {
            box_()
                .child(place(format!(
                    "{}:{}-{}",
                    excerpt.path, excerpt.start, excerpt.end
                )))
                .when(!excerpt.caption.is_empty(), |it| {
                    it.child(div().text_color(muted).child(excerpt.caption.clone()))
                })
        }));
        if !stop.notes.is_empty() {
            let notes = stop.notes.iter().enumerate().map(|(index, note)| {
                let file = note.path.rsplit('/').next().unwrap_or(&note.path);
                div()
                    .flex()
                    .gap_2()
                    .text_xs()
                    .child(
                        div()
                            .flex_none()
                            .size(px(18.))
                            .rounded_full()
                            .bg(colors.info.opacity(0.16))
                            .text_color(colors.info_foreground)
                            .text_size(px(10.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(marker(index)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(
                                        div()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(note.title.clone()),
                                    )
                                    .child(
                                        place(format!("{file}:{}", note.line)).text_color(muted),
                                    ),
                            )
                            .children(self.guide_text(
                                format!("guide-{position}-note-{index}"),
                                &note.body,
                                detail,
                            )),
                    )
            });
            page = page.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .text_xs()
                            .child(div().font_weight(FontWeight::MEDIUM).child(copy::NOTES))
                            .child(div().text_color(muted).child(counted(
                                stop.notes.len() as u64,
                                "note",
                                "notes",
                            ))),
                    )
                    .children(notes),
            );
        }
        let others = stop.other_files();
        if !others.is_empty() {
            page = page.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(heading(if stop.excerpts.is_empty() {
                        copy::FILES
                    } else {
                        copy::ALSO
                    }))
                    .child(box_().children(others.iter().map(|file| {
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(icon(AssetIcon::FileCode, 14., muted))
                            .child(place(file.path.clone()))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(muted)
                                    .child(file.note.clone()),
                            )
                    }))),
            );
        }
        if !stop.questions.is_empty() {
            page =
                page.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .text_sm()
                        .child(heading(copy::QUESTIONS))
                        .children(stop.questions.iter().enumerate().filter_map(
                            |(index, question)| {
                                self.guide_text(
                                    format!("guide-{position}-question-{index}"),
                                    question,
                                    detail,
                                )
                            },
                        )),
                );
        }
        let onward = match stops.get(position + 1) {
            Some(next) => Some(
                Button::new("pull-request-guide-onward")
                    .label(copy::NEXT_TITLE.replace("{title}", &next.title))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.guide.step(true);
                        cx.notify();
                    })),
            ),
            None => (!detail.verdicts().is_empty()).then(|| {
                Button::new("pull-request-guide-finish")
                    .label(copy::FINISH)
                    .icon(AssetIcon::MessageSquare)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.guide.seen.insert(position);
                        this.open_review(window, cx);
                    }))
            }),
        };
        page.child(
            div()
                .flex()
                .justify_end()
                .pt_4()
                .border_t_1()
                .border_color(colors.border)
                .children(onward.map(|button| button.size(ButtonSize::Sm))),
        )
        .into_any_element()
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
