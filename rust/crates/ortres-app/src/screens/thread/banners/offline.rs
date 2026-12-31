//! The card for a server that cannot be reached: the `environment-unavailable` banner of
//! `useSystemComposerBanners.tsx`. The technical detail is on the Environments page.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::*;
use ortres_client::supervisor::reducer::{SupervisorConnectionPhase, SupervisorConnectionState};

use super::strings as copy;
use crate::data::LOCAL_ENVIRONMENT;
use crate::live::{self, Live};
use crate::screens::settings::connections::diagnosis::{diagnose, waits_for_approval};
use crate::screens::thread::composer::banner::{NoticeCard, Tone};
use crate::screens::thread::composer::draft::Notice;
use crate::screens::thread::composer::state::Composer;
use crate::ui::InlineButton;

/// `ENVIRONMENT_RECONNECT_WARNING_GRACE_MS`: a short break is not worth a card.
const GRACE: Duration = Duration::from_secs(2);
/// `useEnvironmentDisconnectDelay`
const DISCONNECT_AFTER: Duration = Duration::from_secs(20);

/// A wait that has run out once `is_over`.
pub(super) struct Wait {
    is_over: bool,
    _timer: Task<()>,
}

#[derive(Default)]
pub(super) struct Away {
    /// Since it is trying to reconnect.
    reconnecting: Option<Wait>,
    /// Since it is not connected.
    gone: Option<Wait>,
}

/// The connection of the environment in view while it is not connected.
struct Unavailable {
    id: String,
    label: String,
    state: SupervisorConnectionState,
}

impl Unavailable {
    fn read(cx: &App) -> Option<Self> {
        let live = Live::get(cx)?;
        let environment = live.data()?.environment(None).ok()?;
        let state = environment.connection_state()?;
        if state.phase == SupervisorConnectionPhase::Connected {
            return None;
        }
        let saved = live.saved().iter().find(|it| it.id == environment.id());
        let label = saved
            .map(|it| it.label.clone())
            .or_else(|| environment.label())
            .unwrap_or_else(|| copy::THIS_MACHINE.to_owned());
        Some(Self {
            id: environment.id().to_owned(),
            label,
            state,
        })
    }

    fn is_reconnecting(&self) -> bool {
        matches!(
            self.state.phase,
            SupervisorConnectionPhase::Connecting | SupervisorConnectionPhase::Backoff
        )
    }

    /// The first attempt has nothing to repeat yet.
    fn is_first_attempt(&self) -> bool {
        self.state.phase == SupervisorConnectionPhase::Connecting
            && self.state.attempt <= 1
            && self.state.last_failure.is_none()
    }
}

fn wait(duration: Duration, cx: &mut Context<Composer>, over: fn(&mut Away)) -> Wait {
    Wait {
        is_over: false,
        _timer: cx.spawn(async move |this, cx| {
            cx.background_executor().timer(duration).await;
            let _ = this.update(cx, |this, cx| {
                over(&mut this.banners.away);
                cx.notify();
            });
        }),
    }
}

impl Composer {
    /// Starts and drops the waits as the connection comes and goes.
    pub(super) fn follow_away(&mut self, cx: &mut Context<Self>) {
        let unavailable = Unavailable::read(cx);
        let is_reconnecting = unavailable
            .as_ref()
            .is_some_and(Unavailable::is_reconnecting);
        if !is_reconnecting {
            self.banners.away.reconnecting = None;
        } else if self.banners.away.reconnecting.is_none() {
            self.banners.away.reconnecting = Some(wait(GRACE, cx, |away| {
                if let Some(it) = &mut away.reconnecting {
                    it.is_over = true;
                }
            }));
        }
        if unavailable.is_none() {
            self.banners.away.gone = None;
        } else if self.banners.away.gone.is_none() {
            self.banners.away.gone = Some(wait(DISCONNECT_AFTER, cx, |away| {
                if let Some(it) = &mut away.gone {
                    it.is_over = true;
                }
            }));
        }
    }

    pub(super) fn away_row(&self, cx: &mut Context<Self>) -> Option<NoticeCard> {
        let unavailable = Unavailable::read(cx)?;
        let is_reconnecting = unavailable.is_reconnecting();
        let is_approval = waits_for_approval(&unavailable.state);
        let is_over = |wait: &Option<Wait>| wait.as_ref().is_some_and(|it| it.is_over);
        if is_reconnecting && !is_approval && !is_over(&self.banners.away.reconnecting) {
            return None;
        }
        let label = &unavailable.label;
        let title = if is_approval {
            copy::waits_to_approve(label)
        } else if is_reconnecting {
            copy::reconnecting(label)
        } else {
            copy::offline(label)
        };
        let description =
            diagnose(label, &unavailable.state, None).map(|it| SharedString::from(it.headline));
        let mut actions = Vec::new();
        if !unavailable.is_first_attempt() {
            let words = if is_reconnecting {
                copy::RETRY_NOW
            } else {
                copy::RECONNECT
            };
            let button = InlineButton::new("environment-retry", words).on_click(cx.listener(
                |_, _, _, cx| {
                    if let Some(data) = Live::get(cx).and_then(Live::data) {
                        data.retry(None);
                    }
                },
            ));
            actions.push(button.into_any_element());
        }
        // The server of this computer cannot be switched off from here.
        if unavailable.id != LOCAL_ENVIRONMENT && is_over(&self.banners.away.gone) {
            let id = unavailable.id.clone();
            let button = InlineButton::new("environment-disconnect", copy::DISCONNECT).on_click(
                cx.listener(move |this, _, window, cx| {
                    match live::set_environment_enabled(cx, &id, false) {
                        Ok(()) => crate::shell::navigate("/", cx),
                        Err(error) => {
                            let notice = Notice::error(copy::DISCONNECT_FAILED);
                            this.report(notice.detail(error.to_string()), window, cx);
                        }
                    }
                }),
            );
            actions.push(button.into_any_element());
        }
        let is_blocked = unavailable.state.phase == SupervisorConnectionPhase::Blocked;
        Some(NoticeCard {
            id: "environment-unavailable",
            icon: IconName::WifiOff,
            tone: if is_blocked {
                Tone::Error
            } else {
                Tone::Warning
            },
            title: title.into(),
            description,
            actions,
        })
    }
}
