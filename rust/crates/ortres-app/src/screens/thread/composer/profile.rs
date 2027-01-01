//! The agent profile a new thread starts as, from `AgentProfilePicker.tsx`.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::*;
use serde_json::Value;

use super::control::control;
use super::popup::{Choice, Edge, PopupKind, anchored, step};
use super::state::Composer;
use super::strings as copy;
use crate::data::StreamWatch;
use crate::live;
use crate::theme::Theme;

const RETRY_AFTER: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct Profiles {
    asked: bool,
    watch: Option<StreamWatch>,
}

/// The project and the profile of a new thread that another page opens.
#[derive(Default)]
pub(super) struct AskedProfile(Option<(String, Value)>);

impl Global for AskedProfile {}

/// Has the box for a new thread of `project` start as `profile`.
pub fn ask(project: String, profile: Value, cx: &mut App) {
    cx.set_global(AskedProfile(Some((project, profile))));
}

impl Composer {
    fn watch_profiles(&mut self, cx: &mut Context<Self>) {
        if self.profiles.asked {
            return;
        }
        self.profiles.asked = true;
        live::run(
            cx,
            |data| async move { data.watch_agent_profiles(None).await },
            |this: &mut Self, watch, cx| {
                match watch {
                    Ok(watch) => this.profiles.watch = Some(watch),
                    // Asking again at once would draw and ask without end while there is no answer.
                    Err(_) => cx
                        .spawn(async move |this, cx| {
                            cx.background_executor().timer(RETRY_AFTER).await;
                            this.update(cx, |this, cx| {
                                this.profiles.asked = false;
                                cx.notify();
                            })
                            .ok();
                        })
                        .detach(),
                }
                cx.notify();
                // The stream does not tell when its first value came.
                cx.spawn(async move |this, cx| {
                    for _ in 0..40 {
                        cx.background_executor()
                            .timer(Duration::from_millis(250))
                            .await;
                        let has_come = this.update(cx, |this, cx| {
                            let has_come = this.offered_profiles().is_some();
                            if has_come {
                                cx.notify();
                            }
                            has_come
                        });
                        if has_come.unwrap_or(true) {
                            return;
                        }
                    }
                })
                .detach();
            },
        );
    }

    /// `selectableAgentProfiles`; `None` until the server has answered.
    fn offered_profiles(&self) -> Option<Vec<Value>> {
        let latest = self.profiles.watch.as_ref()?.latest()?;
        let profiles = latest["profiles"].as_array()?.iter();
        let kept = profiles.filter(|profile| profile["archivedAt"].is_null());
        Some(kept.cloned().collect())
    }

    /// Only a thread that does not exist yet can take a profile.
    pub(super) fn profile_button(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.thread_id().is_some() {
            return None;
        }
        self.watch_profiles(cx);
        let offered = self.offered_profiles().unwrap_or_default();
        let chosen = self.picks.profile.as_ref();
        if offered.is_empty() && chosen.is_none() {
            return None;
        }
        let name = chosen.and_then(|profile| profile["name"].as_str());
        let shown: SharedString = name.map(str::to_owned).unwrap_or_default().into();
        let label = format!(
            "{}: {}",
            copy::AGENT_PROFILE,
            name.unwrap_or(copy::NO_PROFILE)
        );
        let is_open = self.popup_is(&PopupKind::Profiles);
        let popup = is_open.then(|| self.profile_list(cx));
        let button = control(
            "composer-profile",
            Some(IconName::Bot),
            shown,
            is_open,
            false,
            cx,
        )
        .aria_label(label)
        .tooltip(|window, cx| Tooltip::new(copy::AGENT_PROFILE).build(window, cx))
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
            this.toggle_popup(PopupKind::Profiles, None, window, cx);
        }));
        Some(anchored(button, Edge::Right, popup).into_any_element())
    }

    fn profile_list(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::installed(cx);
        let (colors, sizes) = (theme.colors, theme.sizes);
        let offered = self.offered_profiles().unwrap_or_default();
        let chosen = self
            .picks
            .profile
            .as_ref()
            .and_then(|profile| profile["id"].as_str());
        let mut rows = vec![Choice::new(copy::NO_PROFILE).checked(chosen.is_none())];
        rows.extend(offered.iter().map(|profile| {
            let name = profile["name"].as_str().unwrap_or_default();
            let choice = Choice::new(name.to_owned())
                .checked(chosen.is_some() && chosen == profile["id"].as_str());
            match profile["description"]
                .as_str()
                .filter(|text| !text.is_empty())
            {
                Some(description) => choice.tip(description.to_owned()),
                None => choice,
            }
        }));
        let count = rows.len();
        let highlighted = self.popup.as_ref().map_or(0, |popup| popup.highlighted);
        let id = "composer-profiles";
        let list = self.choice_rows(id, rows, highlighted, Self::pick_profile, cx);
        let surface = div()
            .id(id)
            .w(px(256.))
            .max_h(px(320.))
            .overflow_y_scroll()
            .rounded(sizes.radius_lg)
            .border_1()
            .border_color(colors.border)
            .bg(colors.popover)
            .text_color(colors.popover_foreground)
            .text_sm()
            .shadow_lg();
        self.popup_frame(surface, cx)
            .role(Role::Menu)
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                match key {
                    "enter" | "space" => this.pick_profile(highlighted, window, cx),
                    "escape" => this.close_popup(window, cx),
                    _ => {
                        let Some(popup) = &mut this.popup else {
                            return;
                        };
                        let Some(next) = step(key, popup.highlighted, count) else {
                            return;
                        };
                        popup.highlighted = next;
                    }
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .child(list)
            .into_any_element()
    }

    /// `applyAgentProfileToDraft`: only what the profile defines changes.
    fn pick_profile(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let offered = self.offered_profiles().unwrap_or_default();
        let profile = index.checked_sub(1).and_then(|at| offered.get(at)).cloned();
        self.start_as(profile, cx);
        self.close_popup(window, cx);
    }

    /// Takes the profile that another page chose for a new thread of this project.
    pub(super) fn take_asked_profile(&mut self, cx: &mut Context<Self>) {
        let project = self.project.as_ref().map(|project| project.id().to_owned());
        if self.thread_id().is_some() || project.is_none() {
            return;
        }
        // Only a match writes to it: every write calls this again.
        let asked = cx.try_global::<AskedProfile>().and_then(|it| it.0.as_ref());
        if asked.is_none_or(|(at, _)| Some(at) != project.as_ref()) {
            return;
        }
        if let Some((_, profile)) = cx.global_mut::<AskedProfile>().0.take() {
            self.start_as(Some(profile), cx);
            cx.notify();
        }
    }

    fn start_as(&mut self, profile: Option<Value>, cx: &mut Context<Self>) {
        if let Some(profile) = &profile {
            let selection = &profile["modelSelection"];
            let config = self.config(cx);
            let providers = config
                .as_deref()
                .and_then(|config| config["providers"].as_array());
            let is_known = providers.is_some_and(|providers| {
                providers
                    .iter()
                    .any(|provider| provider["instanceId"] == selection["instanceId"])
            });
            if selection.is_object() && is_known {
                self.picks.model = Some(selection.clone());
            }
            if let Some(mode) = profile["runtimeMode"].as_str() {
                self.picks.runtime_mode = Some(mode.to_owned());
            }
        }
        self.picks.profile = profile;
    }
}
