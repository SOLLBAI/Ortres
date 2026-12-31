//! Opens the welcome page on a fresh install, as `FirstRunGate.tsx` does: once, when the
//! server's welcome and lists show that nothing was set up yet.

use gpui_kit::*;
use serde_json::{Value, json};

use super::{FirstRunDecision, FirstRunDecisionInput};
use crate::live::{self, Live};

/// The client setting that says setup is done, as the web app stores it.
pub const COMPLETED: &str = "onboardingCompletedAt";

struct Watcher {
    _gate: Entity<Gate>,
}

impl Global for Watcher {}

struct Gate {
    welcome: Option<Value>,
    following: Option<Task<()>>,
    decided: bool,
    _live: Subscription,
}

pub fn watch(cx: &mut App) {
    if cx.has_global::<Watcher>() {
        return;
    }
    let gate = cx.new(|cx| {
        let live = cx.observe_global::<Live>(Gate::check);
        let mut gate = Gate {
            welcome: None,
            following: None,
            decided: false,
            _live: live,
        };
        gate.check(cx);
        gate
    });
    cx.set_global(Watcher { _gate: gate });
}

pub fn complete(cx: &mut App) -> Result<(), crate::live::PreferencesError> {
    let now = crate::screens::snooze::iso_from_ms(crate::live::commands::now_ms());
    live::save_preferences(cx, &[(COMPLETED, json!(now))])
}

impl Gate {
    fn check(&mut self, cx: &mut Context<Self>) {
        if self.decided {
            return;
        }
        let Some(live) = Live::get(cx) else {
            return;
        };
        if !live.preferences().values()[COMPLETED].is_null() {
            self.decided = true;
            self.following = None;
            return;
        }
        let (Some(config), Some(shell)) = (live.server_config(), live.shell()) else {
            return;
        };
        if self.following.is_none() {
            self.following = Some(live::follow(
                cx,
                "subscribeServerLifecycle",
                json!({}),
                |gate: &mut Self, event, cx| {
                    if event["type"] == "welcome" {
                        gate.welcome = Some(event["payload"].clone());
                        gate.check(cx);
                    }
                },
                |_, _, _| {},
            ));
        }
        let Some(snapshot) = &shell.snapshot else {
            return;
        };
        let welcome = self.welcome.as_ref();
        let text = |key: &str| welcome.and_then(|welcome| welcome[key].as_str());
        let created = |key: &str| welcome.is_some_and(|welcome| welcome[key] == true);
        let environment = config["environment"]["environmentId"].as_str();
        let id = environment.unwrap_or_default().to_owned();
        let projects: Vec<_> = snapshot
            .projects
            .iter()
            .map(|row| {
                let root = row.str("workspaceRoot").unwrap_or_default().to_owned();
                (id.clone(), root, row.id().to_owned())
            })
            .collect();
        let threads: Vec<_> = snapshot
            .threads
            .iter()
            .map(|row| {
                let project = row.str("projectId").unwrap_or_default().to_owned();
                let ran = row.get("latestTurn").is_some_and(|turn| !turn.is_null());
                (id.clone(), project, row.id().to_owned(), ran)
            })
            .collect();
        let bootstrap_thread_project = text("bootstrapThreadId").and_then(|thread| {
            threads
                .iter()
                .find(|(_, _, id, _)| id == thread)
                .map(|(_, project, ..)| project.as_str())
        });
        let ready = welcome.is_some() && text("bootstrapStatus") != Some("pending");
        let input = FirstRunDecisionInput {
            enabled: true,
            hydrated: true,
            completed: false,
            bootstrapped: true,
            authoritative: true,
            workspace_authoritative: true,
            workspace_provenance_authoritative: ready,
            catalog_ready: true,
            server_config_available: true,
            workspace_fresh: super::is_fresh_first_run_workspace(
                environment,
                config["cwd"].as_str(),
                text("bootstrapProjectId"),
                created("bootstrapProjectCreated"),
                &projects,
                text("bootstrapThreadId"),
                created("bootstrapThreadCreated"),
                &threads,
                bootstrap_thread_project,
            ),
            project_count: projects.len(),
            thread_count: threads.len(),
        };
        let (decision, persist) = super::resolve_first_run_decision(&input);
        if decision == FirstRunDecision::Pending {
            return;
        }
        self.decided = true;
        self.following = None;
        if decision == FirstRunDecision::Wizard {
            cx.defer(|cx| crate::shell::navigate("/welcome", cx));
        } else if persist {
            // Deferred: saving notifies the observers, this one among them.
            cx.defer(|cx| {
                let _ = complete(cx);
            });
        }
    }
}
