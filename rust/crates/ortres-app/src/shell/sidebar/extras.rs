//! What a row's marks need beside the shell: running terminals, agent profiles and the state of
//! linked issues.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use gpui_kit::*;
use serde_json::{Value, json};

use super::SidebarView;
use super::list::{Entry, ThreadRow};
use super::model::{Status, field};
use crate::live::{self, call_in};

const TERMINALS: &str = "subscribeTerminalMetadata";
const PROFILES: &str = "agentProfiles.subscribe";
const RETRY_AFTER: Duration = Duration::from_secs(30);

#[derive(Default)]
pub struct Extras {
    /// The terminals with something running, by environment, as (thread, terminal).
    running: HashMap<String, HashSet<(String, String)>>,
    profiles: HashMap<String, Vec<Value>>,
    /// The detail of linked issues; `None` while it is asked for.
    issues: HashMap<String, Option<Value>>,
    feeds: HashMap<(String, &'static str), Task<()>>,
    /// Counts the seconds of the threads that are working.
    seconds: Option<Task<()>>,
}

/// The agent profile a thread is fixed to (`resolveAgentProfileHint`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub name: String,
    pub icon: Option<String>,
    pub is_missing: bool,
}

/// `selectRunningSubprocessTerminalIds`, one event of `subscribeTerminalMetadata` at a time.
pub fn apply_terminals(running: &mut HashSet<(String, String)>, event: &Value) {
    let key = |terminal: &Value| {
        let thread = field(terminal, "threadId")?.to_owned();
        Some((thread, field(terminal, "terminalId")?.to_owned()))
    };
    let mut put = |terminal: &Value| {
        let Some(key) = key(terminal) else { return };
        if terminal["hasRunningSubprocess"] == true {
            running.insert(key);
        } else {
            running.remove(&key);
        }
    };
    match field(event, "type") {
        Some("snapshot") => {
            let terminals = event["terminals"].as_array().into_iter().flatten();
            let terminals: Vec<&Value> = terminals.collect();
            running.clear();
            for terminal in terminals {
                if terminal["hasRunningSubprocess"] == true
                    && let Some(key) = key(terminal)
                {
                    running.insert(key);
                }
            }
        }
        Some("upsert") => put(&event["terminal"]),
        Some("remove") => {
            if let Some(key) = key(event) {
                running.remove(&key);
            }
        }
        _ => {}
    }
}

fn issue_key(environment: &str, link: &Value) -> String {
    let part = |name| field(link, name).unwrap_or_default();
    format!(
        "{environment}\0{}\0{}\0{}\0{}",
        part("tracker"),
        part("host"),
        part("scope"),
        part("key")
    )
}

impl Extras {
    pub fn running(&self, environment: &str, thread: &str) -> usize {
        let running = self.running.get(environment).into_iter().flatten();
        running.filter(|(held, _)| held == thread).count()
    }

    pub fn profile(&self, environment: &str, id: &str) -> Option<Profile> {
        let profiles = self.profiles.get(environment)?;
        let found = profiles
            .iter()
            .find(|profile| field(profile, "id") == Some(id));
        Some(match found {
            Some(profile) => Profile {
                name: field(profile, "name").unwrap_or_default().to_owned(),
                icon: field(profile, "icon")
                    .filter(|icon| !icon.is_empty())
                    .map(str::to_owned),
                is_missing: false,
            },
            None => Profile {
                name: super::strings::DELETED_AGENT.to_owned(),
                icon: None,
                is_missing: true,
            },
        })
    }

    /// The state that stands for a thread's issues: an open one, else the first known.
    pub fn issue_state(&self, environment: &str, links: &[Value]) -> Option<&Value> {
        let states = links.iter().filter_map(|link| {
            let detail = self.issues.get(&issue_key(environment, link))?.as_ref()?;
            detail.get("state")
        });
        let states: Vec<&Value> = states.collect();
        let open = states.iter().find(|state| state["category"] == "open");
        open.or_else(|| states.first()).copied()
    }

    fn take(&mut self, environment: &str, method: &str, value: &Value) {
        if method == TERMINALS {
            let running = self.running.entry(environment.to_owned()).or_default();
            apply_terminals(running, value);
        } else if let Some(profiles) = value["profiles"].as_array() {
            self.profiles
                .insert(environment.to_owned(), profiles.clone());
        }
    }
}

impl SidebarView {
    /// Asks for what the rows on the list need and do not have.
    pub(super) fn follow_extras(&mut self, cx: &mut Context<Self>) {
        let rows: Vec<ThreadRow> = self
            .list
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Thread { row, .. } => Some(row.clone()),
                _ => None,
            })
            .collect();
        for row in &rows {
            let environment = self.environment_of(&row.id);
            if row.profile.is_some() {
                self.feed(environment.clone(), PROFILES, cx);
            }
            self.feed(environment.clone(), TERMINALS, cx);
            let reads = self.config_of(&row.id).is_some_and(|config| {
                config.pointer("/environment/capabilities/issues") == Some(&Value::Bool(true))
            });
            if reads {
                for link in &row.issues {
                    self.ask_issue(&environment, link, cx);
                }
            }
        }
        let counts = rows.iter().any(|row| {
            row.since_ms.is_some()
                && matches!(
                    row.status,
                    Status::Preparing | Status::Working | Status::Waiting
                )
        });
        if !counts {
            self.extras.seconds = None;
        } else if self.extras.seconds.is_none() {
            self.extras.seconds = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    let drawn = this.update(cx, |this, cx| {
                        this.now_ms = crate::live::commands::now_ms();
                        cx.notify();
                    });
                    if drawn.is_err() {
                        return;
                    }
                }
            }));
        }
    }

    fn feed(&mut self, environment: String, method: &'static str, cx: &mut Context<Self>) {
        let key = (environment.clone(), method);
        if self.extras.feeds.contains_key(&key) {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            loop {
                let owner = environment.clone();
                let Ok(request) = this.update(cx, |_, cx| {
                    live::request(cx, move |data| async move {
                        data.subscribe(Some(&owner), method, json!({})).await
                    })
                }) else {
                    return;
                };
                // Without the permission or the method the rows stay without the mark.
                if let Ok(mut stream) = request.await {
                    while let Some(Ok(values)) = stream.next().await {
                        let taken = this.update(cx, |this, cx| {
                            for value in &values {
                                this.extras.take(&environment, method, value);
                            }
                            cx.notify();
                        });
                        if taken.is_err() {
                            return;
                        }
                    }
                }
                cx.background_executor().timer(RETRY_AFTER).await;
            }
        });
        self.extras.feeds.insert(key, task);
    }

    fn ask_issue(&mut self, environment: &str, link: &Value, cx: &mut Context<Self>) {
        let key = issue_key(environment, link);
        if self.extras.issues.contains_key(&key) {
            return;
        }
        self.extras.issues.insert(key.clone(), None);
        let request = json!({
            "projectId": link["projectId"],
            "tracker": link["tracker"],
            "host": link["host"],
            "scope": link["scope"],
            "key": link["key"],
        });
        let owner = Some(environment.to_owned());
        call_in(
            cx,
            owner,
            "issues.detail",
            request,
            move |this, answer, cx| {
                // Without an answer the badge stays without a state.
                if let Ok(detail) = answer {
                    this.extras.issues.insert(key, Some(detail));
                    cx.notify();
                }
            },
        );
    }
}
