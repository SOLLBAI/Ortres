//! What the device hub tells beside the picture: element frames over the screen, the event log of
//! a simulator and the fold of an Android device.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::*;
use ortres_client::connection::{DeviceEventLog, DeviceStreamTarget, LogEntry};
use serde_json::{Value, json};

use super::super::browser::wire;
use super::super::shared::failure;
use super::model::{self, AxElement, Device, State};
use super::strings;
use super::view::DeviceView;
use crate::live;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant};

const TREE_INTERVAL: Duration = Duration::from_secs(2);
const FOLD_RETRY: Duration = Duration::from_secs(3);

#[derive(Default)]
pub struct Extras {
    pub overlay: bool,
    pub log_open: bool,
    pub(super) tree: Option<Tree>,
    pub(super) log: Option<Log>,
    pub(super) fold: Option<Fold>,
    /// The host whose retry is on its way.
    retrying: Option<String>,
}

pub struct Tree {
    pub(super) target: DeviceStreamTarget,
    pub(super) elements: Vec<AxElement>,
    _poll: Task<()>,
}

pub struct Log {
    pub(super) target: DeviceStreamTarget,
    pub(super) entries: Vec<LogEntry>,
    _stream: DeviceEventLog,
    _events: Task<()>,
}

pub struct Fold {
    pub(super) target: DeviceStreamTarget,
    /// `None` until the hub answered.
    pub(super) state: Option<model::Fold>,
    pub(super) pending: bool,
    _retry: Task<()>,
}

fn target(device: &Device) -> DeviceStreamTarget {
    DeviceStreamTarget {
        host_id: device.host_id.clone(),
        device_id: device.id.clone(),
    }
}

impl DeviceView {
    /// Runs what the open device and the panel ask for, and ends the rest.
    pub(super) fn sync_extras(&mut self, cx: &mut Context<Self>) {
        // Recorded screens hold their answers themselves.
        if self.recorded {
            return;
        }
        let device = self.active().filter(|_| self.shown);
        let simulator = device
            .as_ref()
            .filter(|device| device.ios && self.undecodable(device).is_none());
        let tree = simulator.filter(|_| self.extras.overlay).map(target);
        let log = simulator
            .filter(|_| self.tools.is_some() && self.extras.log_open)
            .map(target);
        let fold = device
            .as_ref()
            .filter(|device| !device.ios && self.runs_commands(device))
            .map(target);

        if self.extras.tree.as_ref().map(|held| &held.target) != tree.as_ref() {
            self.extras.tree = tree.map(|target| Tree {
                target,
                elements: Vec::new(),
                _poll: cx.spawn(async move |this, cx| {
                    while this.update(cx, |this, cx| this.read_tree(cx)).is_ok() {
                        cx.background_executor().timer(TREE_INTERVAL).await;
                    }
                }),
            });
        }
        if self.extras.log.as_ref().map(|held| &held.target) != log.as_ref() {
            self.extras.log = log.and_then(|target| Self::follow_log(target, cx));
        }
        if self.extras.fold.as_ref().map(|held| &held.target) != fold.as_ref() {
            self.extras.fold = fold.map(|target| Fold {
                target,
                state: None,
                pending: false,
                _retry: cx.spawn(async move |this, cx| {
                    loop {
                        let asked = this.update(cx, |this, cx| {
                            let held = this.extras.fold.as_ref();
                            let unknown = held.is_some_and(|it| it.state.is_none());
                            if unknown {
                                this.send_fold(None, cx);
                            }
                            unknown
                        });
                        if !matches!(asked, Ok(true)) {
                            break;
                        }
                        cx.background_executor().timer(FOLD_RETRY).await;
                    }
                }),
            });
        }
    }

    fn read_tree(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.extras.tree.as_ref().map(|held| held.target.clone()) else {
            return;
        };
        let asked = target.clone();
        wire::request(
            cx,
            |session| async move { session.http().device_accessibility(&asked).await },
            move |this, answer, cx| {
                // A failed read keeps the last frames; the next one replaces them.
                let Ok((200..=299, body)) = answer else {
                    return;
                };
                let tree = serde_json::from_slice::<Value>(&body).ok();
                let elements = tree.as_ref().and_then(model::ax_elements);
                if let Some(held) = &mut this.extras.tree
                    && held.target == target
                    && let Some(elements) = elements
                {
                    held.elements = elements;
                    cx.notify();
                }
            },
        );
    }

    fn follow_log(target: DeviceStreamTarget, cx: &mut Context<Self>) -> Option<Log> {
        let (session, runtime) = wire::server(cx)?;
        let (stream, mut batches) =
            DeviceEventLog::start(session.http().clone(), target.clone(), &runtime);
        let events = cx.spawn(async move |this, cx| {
            while let Some(batch) = batches.recv().await {
                let taken = this.update(cx, |this, cx| {
                    if let Some(log) = &mut this.extras.log {
                        model::append_log(&mut log.entries, batch);
                        cx.notify();
                    }
                });
                if taken.is_err() {
                    break;
                }
            }
        });
        Some(Log {
            target,
            entries: Vec::new(),
            _stream: stream,
            _events: events,
        })
    }

    /// Reads the fold of the Android device, or with a posture changes it.
    pub(super) fn send_fold(&mut self, posture: Option<&'static str>, cx: &mut Context<Self>) {
        let Some(fold) = &mut self.extras.fold else {
            return;
        };
        if fold.pending {
            return;
        }
        fold.pending = true;
        let target = fold.target.clone();
        let asked = target.clone();
        cx.notify();
        wire::request(
            cx,
            |session| async move { session.http().device_fold(&asked, posture).await },
            move |this, answer, cx| {
                let Some(fold) = &mut this.extras.fold else {
                    return;
                };
                if fold.target != target {
                    return;
                }
                fold.pending = false;
                let answer = answer.ok().map(|(status, body)| {
                    let body = serde_json::from_slice::<Value>(&body).unwrap_or_default();
                    model::Fold::read(status, &body)
                });
                match answer {
                    Some(Ok(state)) => fold.state = Some(state),
                    // Only a change says why it failed; a read is asked again.
                    _ if posture.is_none() => {}
                    Some(Err(why)) => this.error = Some(why),
                    None => this.error = Some(strings::FOLD_FAILED.to_owned()),
                }
                cx.notify();
            },
        );
    }

    fn retry_host(&mut self, host_id: String, cx: &mut Context<Self>) {
        self.extras.retrying = Some(host_id.clone());
        cx.notify();
        let payload = json!({ "retryHostId": host_id });
        live::call(cx, "device.list", payload, |this, result, cx| {
            this.extras.retrying = None;
            if let Err(error) = result {
                this.error = Some(failure(&error));
            }
            cx.notify();
        });
    }

    /// `DeviceHostUpdates`: a box for each host whose tools are on their way or failed.
    pub(super) fn host_updates(
        &self,
        state: &State,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let muted = theme.colors.muted_foreground;
        let busy = self.extras.retrying.is_some();
        state
            .host_updates()
            .into_iter()
            .enumerate()
            .map(|(index, (host, failed, words))| {
                let help = failed.then(|| {
                    div()
                        .mt_1()
                        .text_color(muted)
                        .child(strings::HOST_FAILED_HELP)
                });
                let retry = (failed && state.retries_hosts).then(|| {
                    let id = host.id.clone();
                    let words = if self.extras.retrying.as_ref() == Some(&host.id) {
                        strings::RETRYING
                    } else {
                        strings::RETRY
                    };
                    Button::new(format!("device-host-retry-{index}"))
                        .label(words)
                        .size(ButtonSize::Xs)
                        .variant(ButtonVariant::Outline)
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.retry_host(id.clone(), cx);
                        }))
                });
                div()
                    .id(("device-host-update", index))
                    .role(if failed { Role::Alert } else { Role::Status })
                    .flex()
                    .flex_none()
                    .items_start()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .border_1()
                    .border_color(theme.colors.border.opacity(0.6))
                    .rounded(theme.sizes.radius_md)
                    .text_xs()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(host.label.clone()),
                            )
                            .child(div().text_color(muted).child(words.to_owned()))
                            .children(help),
                    )
                    .children(retry)
                    .into_any_element()
            })
            .collect()
    }

    /// The frames of the elements, laid where the picture is drawn in the stage.
    pub(super) fn element_frames(&self, theme: &Theme) -> Vec<Div> {
        let (Some(tree), Some(frame)) = (&self.extras.tree, self.screen.picture.size()) else {
            return Vec::new();
        };
        let stage = (
            f32::from(self.stage.size.width),
            f32::from(self.stage.size.height),
        );
        let fit = (stage.0 / frame.0).min(stage.1 / frame.1);
        let drawn = (frame.0 * fit, frame.1 * fit);
        if !(drawn.0 > 0. && drawn.1 > 0.) {
            return Vec::new();
        }
        let origin = ((stage.0 - drawn.0) / 2., (stage.1 - drawn.1) / 2.);
        let info = theme.colors.info;
        tree.elements
            .iter()
            .map(|element| {
                let name = (!element.label.is_empty()).then(|| {
                    div()
                        .absolute()
                        .top(px(-14.))
                        .left_0()
                        .max_w_full()
                        .truncate()
                        .rounded(px(2.))
                        .px_1()
                        .bg(info)
                        .text_size(theme.typography.text_3xs)
                        .line_height(px(14.))
                        .text_color(white())
                        .child(element.label.clone())
                });
                div()
                    .absolute()
                    .left(px(origin.0 + element.x * drawn.0))
                    .top(px(origin.1 + element.y * drawn.1))
                    .w(px(element.width * drawn.0))
                    .h(px(element.height * drawn.1))
                    .border_1()
                    .border_color(info.opacity(0.8))
                    .bg(info.opacity(0.1))
                    .children(name)
            })
            .collect()
    }

    /// The part of the tools panel that shows the event log; it streams only while open.
    pub(super) fn event_log(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let open = self.extras.log_open;
        let muted = theme.colors.muted_foreground;
        let chevron = if open {
            IconName::ChevronUp
        } else {
            IconName::ChevronDown
        };
        let header = div()
            .id("device-log-toggle")
            .role(Role::Button)
            .flex()
            .items_center()
            .gap(px(6.))
            .px_3()
            .py(px(10.))
            .border_b_1()
            .border_color(theme.colors.border)
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(muted)
            .cursor_pointer()
            .child(div().flex_1().child(strings::EVENT_LOG))
            .child(Icon::new(chevron).size(px(14.)))
            .on_click(cx.listener(|this, _, _, cx| {
                this.extras.log_open = !this.extras.log_open;
                this.sync_extras(cx);
                cx.notify();
            }));
        let entries = open.then(|| {
            let held: &[LogEntry] = self.extras.log.as_ref().map_or(&[], |log| &log.entries);
            let none = held
                .is_empty()
                .then(|| div().text_color(muted).child(strings::NO_EVENTS));
            div()
                .id("device-log")
                .max_h(px(256.))
                .overflow_y_scroll()
                .px_3()
                .py_2()
                .font_family(theme.typography.code_font_family.clone())
                .text_size(theme.typography.text_2xs)
                .line_height(relative(1.625))
                .children(none)
                .children(held.iter().map(|entry| {
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            div()
                                .flex_none()
                                .text_color(muted)
                                .child(model::clock(&entry.timestamp).to_owned()),
                        )
                        .child(div().min_w_0().truncate().child(entry.summary.clone()))
                }))
        });
        div().child(header).children(entries)
    }
}
