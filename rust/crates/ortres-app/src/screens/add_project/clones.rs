//! The notices of running clones (`ProjectCloneToastCoordinator.tsx`). Every environment is
//! followed once it is connected, and a notice acts on the one its clone runs on.

use std::collections::HashMap;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Sizable as _, WindowExt as _};
use gpui_kit::*;
use serde_json::{Value, json};

use super::strings;
use crate::live::commands::{new_id, notify_failure};
use crate::live::{self, Following, Live};
use crate::shell::navigate;

struct Clones(Entity<Watcher>);

impl Global for Clones {}

/// The environment a clone runs on and the project it makes.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Place {
    environment: String,
    project: String,
}

impl Place {
    fn notice(&self) -> SharedString {
        format!("clone-{}-{}", self.environment, self.project).into()
    }
}

struct Watcher {
    window: AnyWindowHandle,
    /// What each clone's notice shows, and whether it says the clone is done.
    shown: HashMap<Place, (String, bool)>,
    /// Attempts whose notice the user closed.
    closed: HashMap<Place, String>,
    /// The stream of each environment.
    follows: HashMap<String, Following>,
    _live: Subscription,
}

pub fn watch(window: &mut Window, cx: &mut App) {
    if Live::get(cx).and_then(Live::data).is_none() {
        return;
    }
    if let Some(Clones(watcher)) = cx.try_global::<Clones>() {
        let watcher = watcher.clone();
        watcher.update(cx, Watcher::start);
        return;
    }
    let handle = window.window_handle();
    let watcher = cx.new(|cx| Watcher::new(handle, cx));
    watcher.update(cx, Watcher::start);
    cx.set_global(Clones(watcher));
}

/// Lets the watcher of a closed window go.
pub fn release(cx: &mut App) {
    if cx.has_global::<Clones>() {
        cx.remove_global::<Clones>();
    }
}

/// `projectCloneDisplayName`
pub fn name(clone: &Value) -> &str {
    let repository = clone.pointer("/repository/nameWithOwner");
    repository.and_then(Value::as_str).unwrap_or_else(|| {
        let path = clone.get("destinationPath").and_then(Value::as_str);
        let path = path.unwrap_or_default();
        path.split(['/', '\\'])
            .rfind(|part| !part.is_empty())
            .unwrap_or(path)
    })
}

/// `projectCloneProgressSummary`
pub fn progress(clone: &Value) -> String {
    let text = |key: &str| clone.get(key).and_then(Value::as_str);
    let stage = match text("stage") {
        Some("counting") => strings::STAGE_COUNTING,
        Some("receiving") => strings::STAGE_RECEIVING,
        Some("resolving") => strings::STAGE_RESOLVING,
        Some("checkout") => strings::STAGE_CHECKOUT,
        _ => strings::STAGE_CONNECTING,
    };
    let mut parts = vec![stage.to_owned()];
    if let Some(percent) = clone.get("percent").and_then(Value::as_u64) {
        parts.push(format!("{percent}%"));
    }
    // The detail carries git's last transfer speed, which a stall makes a lie.
    if clone.get("stalled") == Some(&Value::Bool(true)) {
        parts.push(strings::STALLED.to_owned());
    } else if let Some(detail) = text("detail").filter(|detail| !detail.is_empty()) {
        parts.push(detail.to_owned());
    }
    parts.join(" · ")
}

impl Watcher {
    fn new(window: AnyWindowHandle, cx: &mut Context<Self>) -> Self {
        Self {
            window,
            shown: HashMap::new(),
            closed: HashMap::new(),
            follows: HashMap::new(),
            _live: cx.observe_global::<Live>(Self::start),
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let environments = Live::get(cx).map(Live::environments).unwrap_or_default();
        // The notices of an environment that was removed go with it.
        let known = |id: &String| environments.iter().any(|it| it.id == *id);
        let removed: Vec<String> = self
            .follows
            .keys()
            .filter(|id| !known(id))
            .cloned()
            .collect();
        for id in removed {
            self.follows.remove(&id);
            self.forget_gone(&id, &[], cx);
        }
        for environment in environments.into_iter().filter(|it| it.connected) {
            let id = environment.id;
            let following = self.follows.entry(id.clone()).or_default();
            if !following.is_due_on(Some(&id), cx) {
                continue;
            }
            let (heard, ended) = (id.clone(), id.clone());
            let task = live::follow_in(
                cx,
                id.clone(),
                "subscribeProjectClones",
                json!({}),
                move |this: &mut Self, clones, cx| this.show(&heard, &clones, cx),
                // The next connection starts it again.
                move |this, _, _| {
                    if let Some(following) = this.follows.get_mut(&ended) {
                        following.end();
                    }
                },
            );
            following.start_on(task, Some(&id), cx);
        }
    }

    fn show(&mut self, environment: &str, clones: &Value, cx: &mut Context<Self>) {
        let Some(clones) = clones.as_array() else {
            return;
        };
        for clone in clones {
            let text = |key: &str| clone.get(key).and_then(Value::as_str).unwrap_or_default();
            let place = Place {
                environment: environment.to_owned(),
                project: text("projectId").to_owned(),
            };
            let phase = text("phase");
            let attempt = text("startedAt").to_owned();
            let key = format!("{attempt}:{phase}:{}", progress(clone));
            if self.shown.get(&place).is_some_and(|(it, _)| *it == key) {
                continue;
            }
            // A clone that was over before anyone watched has nothing left to say.
            if phase == "done" && !self.shown.contains_key(&place) {
                continue;
            }
            self.shown.insert(place.clone(), (key, phase == "done"));
            let closed = self.closed.get(&place) == Some(&attempt);
            if closed && phase == "running" {
                continue;
            }
            let note = self.note(clone, place, attempt, cx);
            let window = self.window;
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| window.push_notification(note, cx));
            });
        }
        self.forget_gone(environment, clones, cx);
    }

    /// Closes the notices of clones their environment no longer lists, as after their project is
    /// removed. The notice of a finished clone goes by itself.
    fn forget_gone(&mut self, environment: &str, clones: &[Value], cx: &mut Context<Self>) {
        let listed = |place: &Place| {
            place.environment != environment
                || clones.iter().any(|clone| {
                    clone.get("projectId").and_then(Value::as_str) == Some(&place.project)
                })
        };
        let window = self.window;
        self.closed.retain(|place, _| listed(place));
        self.shown.retain(|place, (_, done)| {
            if listed(place) {
                return true;
            }
            if !*done {
                let id = place.notice();
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, cx| {
                        window.remove_notification1::<Clones>(id, cx);
                    });
                });
            }
            false
        });
    }

    fn note(
        &self,
        clone: &Value,
        place: Place,
        attempt: String,
        cx: &mut Context<Self>,
    ) -> Notification {
        let text = |key: &str| clone.get(key).and_then(Value::as_str);
        let destination = text("destinationPath").unwrap_or_default().to_owned();
        let name = name(clone);
        let watcher = cx.weak_entity();
        let id = place.notice();
        let note = match text("phase") {
            Some("running") => {
                let target = place.clone();
                Notification::info(progress(clone))
                    .title(strings::CLONING_NAME.replace("{name}", name))
                    .content(|_, _, cx| tools(None, cx))
                    .action(move |_, _, _| {
                        let target = target.clone();
                        Button::new("clone-cancel")
                            .label(strings::CANCEL)
                            .outline()
                            .xsmall()
                            .on_click(move |_, window, cx| {
                                act(
                                    "projectClone.cancel",
                                    strings::FAILED_CANCEL,
                                    &target,
                                    window,
                                    cx,
                                );
                            })
                    })
            }
            Some("done") => {
                let target = place.clone();
                Notification::success(destination)
                    .title(strings::CLONED_NAME.replace("{name}", name))
                    .action(move |_, _, cx| {
                        let target = target.clone();
                        let note = cx.entity().downgrade();
                        Button::new("clone-open")
                            .label(strings::OPEN_PROJECT)
                            .outline()
                            .xsmall()
                            .on_click(move |_, window, cx| {
                                let Place {
                                    environment,
                                    project,
                                } = &target;
                                let route =
                                    format!("/new?project={project}&environment={environment}");
                                navigate(route, cx);
                                let _ = note.update(cx, |note, cx| note.dismiss(window, cx));
                            })
                    })
            }
            phase => {
                let target = place.clone();
                let note = if phase == Some("cancelled") {
                    Notification::info(destination)
                        .title(strings::CANCELLED_NAME.replace("{name}", name))
                } else {
                    let error = text("error").unwrap_or(strings::CLONE_FAILED_PLAIN);
                    Notification::error(error.to_owned())
                        .title(strings::FAILED_NAME.replace("{name}", name))
                };
                let gone = place.clone();
                note.content(move |_, _, cx| tools(Some(gone.clone()), cx))
                    .action(move |_, _, _| {
                        let target = target.clone();
                        Button::new("clone-retry")
                            .label(strings::RETRY)
                            .outline()
                            .xsmall()
                            .on_click(move |_, window, cx| {
                                act(
                                    "projectClone.retry",
                                    strings::FAILED_RETRY,
                                    &target,
                                    window,
                                    cx,
                                );
                            })
                    })
            }
        };
        let note = note.id1::<Clones>(id).on_close(move |_, cx| {
            let (place, attempt) = (place.clone(), attempt.clone());
            let _ = watcher.update(cx, |watcher, _| watcher.closed.insert(place, attempt));
        });
        if text("phase") == Some("done") {
            note.autohide(true)
        } else {
            note.autohide(false)
        }
    }
}

/// The row under a notice that stays. It has its own close button, as the one in the corner
/// shows only under the pointer.
fn tools(gone: Option<Place>, cx: &mut Context<Notification>) -> AnyElement {
    let remove = gone.map(|gone| {
        Button::new("clone-remove")
            .label(strings::REMOVE_PROJECT)
            .outline()
            .xsmall()
            .on_click(move |_, window, cx| remove_project(&gone, window, cx))
    });
    let dismiss = Button::new("clone-dismiss")
        .label(strings::DISMISS)
        .ghost()
        .xsmall()
        .on_click(cx.listener(|note, _, window, cx| note.dismiss(window, cx)));
    div()
        .flex()
        .gap_2()
        .pt_2()
        .children(remove)
        .child(dismiss)
        .into_any_element()
}

fn act(
    method: &'static str,
    failed: &'static str,
    place: &Place,
    window: &mut Window,
    cx: &mut App,
) {
    let handle = window.window_handle();
    let request = json!({ "projectId": place.project });
    let environment = Some(place.environment.clone());
    if let Some(Clones(watcher)) = cx.try_global::<Clones>() {
        let watcher = watcher.clone();
        watcher.update(cx, |_, cx| {
            live::call_in(cx, environment, method, request, move |_, answer, cx| {
                if let Err(error) = answer {
                    notify_failure(handle, failed, &error, cx);
                }
            });
        });
    }
}

/// `useRemoveClonedProject`: without `force`, so a thread made since the clone failed is kept.
fn remove_project(place: &Place, window: &mut Window, cx: &mut App) {
    let handle = window.window_handle();
    let request = json!({
        "type": "project.delete",
        "commandId": new_id(),
        "projectId": place.project,
    });
    let project = place.project.clone();
    let environment = Some(place.environment.clone());
    if let Some(Clones(watcher)) = cx.try_global::<Clones>() {
        let watcher = watcher.clone();
        watcher.update(cx, |_, cx| {
            let method = "projects.mutate";
            live::call_in(cx, environment, method, request, move |_, answer, cx| {
                if let Err(error) = answer {
                    return notify_failure(handle, strings::FAILED_REMOVE, &error, cx);
                }
                let route = crate::shell::notifications::open_route(cx);
                let its_draft = route.is_some_and(|route| {
                    route.pathname() == "/new" && route.query("project").as_ref() == Some(&project)
                });
                if its_draft {
                    navigate("/", cx);
                }
            });
        });
    }
}

#[cfg(test)]
mod tests;
