//! The machines a thread's project is on, for the picker that says where it runs
//! (`useLogicalProjectEnvironments.ts`, `BranchToolbarEnvironmentSelector.tsx`).

use std::sync::Arc;

use gpui_kit::App;
use gpui_kit::assets::IconName;
use ortres_client::locale_compare::locale_compare;
use ortres_client::store::Row;
use serde_json::Value;

use super::strings;
use crate::data::LOCAL_ENVIRONMENT;
use crate::live::Live;

/// One connected environment.
pub struct Known {
    pub id: String,
    pub label: String,
    /// The app's own server.
    pub primary: bool,
    pub connected: bool,
    pub config: Option<Arc<Value>>,
    pub projects: Vec<Row>,
}

impl Known {
    /// What [`icon`] draws for it.
    pub fn kind(&self) -> &str {
        let config = self.config.as_deref();
        let kind = config.and_then(|config| {
            config["settings"]["environmentIcon"]
                .as_str()
                .or_else(|| config["environment"]["platform"]["machine"].as_str())
        });
        kind.unwrap_or("server")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Machine {
    pub id: String,
    pub label: String,
    pub primary: bool,
    pub kind: String,
    /// `None` where the folder for threads without a project still has to be made.
    pub project_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Machines {
    pub list: Vec<Machine>,
    /// The environment the app shows.
    pub active: String,
}

impl Machines {
    pub fn read(project: Option<&Row>, new_thread: bool, cx: &App) -> Self {
        let Some((live, project)) = Live::get(cx).zip(project) else {
            return Self::default();
        };
        let Some(data) = live.data() else {
            return Self::default();
        };
        let Some(active) = data.active_id() else {
            return Self::default();
        };
        let known = known(live);
        let separate = live
            .preferences()
            .values()
            .get("sidebarProjectGroupingMode")
            .and_then(Value::as_str)
            == Some("separate");
        Self {
            list: machines_of(&known, &active, project, new_thread, separate),
            active,
        }
    }

    pub fn current(&self) -> Option<&Machine> {
        self.list.iter().find(|machine| machine.id == self.active)
    }

    /// The one `composer.cycleHost` moves to.
    pub fn next(&self) -> Option<&Machine> {
        let at = self
            .list
            .iter()
            .position(|machine| machine.id == self.active);
        let after = at.map_or(0, |at| at + 1);
        self.list.get(after % self.list.len().max(1))
    }

    /// `shouldShowEnvironmentIndicator`
    pub fn is_shown(&self) -> bool {
        self.list.len() > 1 || self.current().is_some_and(|machine| !machine.primary)
    }
}

/// Every environment, as the server names it or as it was saved.
pub fn known(live: &Live) -> Vec<Known> {
    let data = live.data();
    let environments = data.map(|data| data.environments()).unwrap_or_default();
    environments
        .iter()
        .map(|environment| {
            let id = environment.id().to_owned();
            let config = environment.server_config();
            let named = config
                .as_ref()
                .and_then(|config| config["environment"]["label"].as_str())
                .filter(|label| !label.trim().is_empty());
            let saved = live.saved().iter().find(|saved| saved.id == id);
            let primary = id == LOCAL_ENVIRONMENT;
            let label = named
                .or_else(|| saved.map(|saved| saved.label.as_str()))
                .unwrap_or(if primary { strings::THIS_DEVICE } else { &id })
                .to_owned();
            let shell = environment.shell();
            let projects = shell
                .as_ref()
                .and_then(|shell| shell.snapshot.as_ref())
                .map(|snapshot| snapshot.projects.to_vec())
                .unwrap_or_default();
            Known {
                primary,
                connected: environment.status()
                    == ortres_client::connection::ConnectionStatus::Connected,
                label,
                config,
                projects,
                id,
            }
        })
        .collect()
}

/// What makes two folders on two machines the same project.
fn repository(project: &Row) -> Option<&str> {
    let identity = project.get("repositoryIdentity")?;
    identity["origin"]["canonicalKey"]
        .as_str()
        .or_else(|| identity["canonicalKey"].as_str())
        .filter(|key| !key.is_empty())
}

fn is_scratch(project: &Row) -> bool {
    project.get("isScratch") == Some(&Value::Bool(true))
}

fn machines_of(
    known: &[Known],
    active: &str,
    project: &Row,
    new_thread: bool,
    separate: bool,
) -> Vec<Machine> {
    // A new thread without a project can move to any machine that has a folder for such threads.
    let scratch = new_thread && is_scratch(project);
    let mut list: Vec<Machine> = known
        .iter()
        .filter_map(|environment| {
            let is_active = environment.id == active;
            let project_id = if is_active {
                Some(project.id().to_owned())
            } else if scratch {
                let config = environment.config.as_ref();
                let has_folder =
                    config.is_some_and(|config| config["scratchWorkspaceRoot"].is_string());
                if !(environment.connected && has_folder) {
                    return None;
                }
                let found = environment.projects.iter().find(|row| is_scratch(row));
                found.map(|row| row.id().to_owned())
            } else {
                let key = repository(project).filter(|_| !separate)?;
                let mut projects = environment.projects.iter();
                let found = projects.find(|row| repository(row) == Some(key))?;
                Some(found.id().to_owned())
            };
            Some(Machine {
                id: environment.id.clone(),
                label: environment.label.clone(),
                primary: environment.primary,
                kind: environment.kind().to_owned(),
                project_id,
            })
        })
        .collect();
    list.sort_by(|a, b| {
        b.primary
            .cmp(&a.primary)
            .then_with(|| locale_compare(&a.label, &b.label))
    });
    list
}

/// `EnvironmentMachineIcon`
pub fn icon(kind: &str) -> IconName {
    match kind {
        "cloud" => IconName::Cloud,
        "linux" => IconName::Terminal,
        "desktop" => IconName::Monitor,
        "laptop" => IconName::Laptop,
        "mac-mini" => IconName::HardDrive,
        "mac-studio" => IconName::PcCase,
        _ => IconName::Server,
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use serde_json::json;

    use super::*;

    fn known(id: &str, label: &str, projects: &[Value]) -> Known {
        Known {
            id: id.to_owned(),
            label: label.to_owned(),
            primary: id == LOCAL_ENVIRONMENT,
            connected: true,
            config: Some(Arc::new(json!({ "scratchWorkspaceRoot": "/scratch" }))),
            projects: projects.iter().cloned().map(row).collect(),
        }
    }

    fn row(value: Value) -> Row {
        Row::from(value)
    }

    fn project(id: &str, repository: &str) -> Value {
        json!({ "id": id, "repositoryIdentity": { "canonicalKey": repository } })
    }

    fn ids(list: &[Machine]) -> Vec<(&str, Option<&str>)> {
        list.iter()
            .map(|machine| (&*machine.id, machine.project_id.as_deref()))
            .collect()
    }

    #[test]
    fn a_project_is_offered_on_the_machines_that_have_its_repository() {
        let all = [
            known("b", "Beta", &[project("p2", "host/repo")]),
            known("a", "Alpha", &[project("p3", "host/repo")]),
            known("other", "Other", &[project("p4", "host/else")]),
            known(LOCAL_ENVIRONMENT, "Zed", &[project("p1", "host/repo")]),
        ];
        let held = row(project("p1", "host/repo"));
        let list = machines_of(&all, LOCAL_ENVIRONMENT, &held, true, false);
        let expected = [
            (LOCAL_ENVIRONMENT, Some("p1")),
            ("a", Some("p3")),
            ("b", Some("p2")),
        ];
        assert_eq!(ids(&list), expected);
        let separate = machines_of(&all, LOCAL_ENVIRONMENT, &held, true, true);
        assert_eq!(ids(&separate), [(LOCAL_ENVIRONMENT, Some("p1"))]);
    }

    #[test]
    fn a_thread_without_a_project_can_run_on_any_machine_with_a_folder_for_it() {
        let scratch = json!({ "id": "s", "isScratch": true });
        let mut off = known("off", "Off", &[]);
        off.connected = false;
        let all = [
            known(LOCAL_ENVIRONMENT, "Local", std::slice::from_ref(&scratch)),
            known("a", "Alpha", &[]),
            off,
        ];
        let list = machines_of(&all, LOCAL_ENVIRONMENT, &row(scratch), true, false);
        assert_eq!(ids(&list), [(LOCAL_ENVIRONMENT, Some("s")), ("a", None)]);
    }

    #[test]
    fn the_picker_shows_for_several_machines_or_a_remote_one() {
        let mut machines = Machines {
            list: machines_of(
                &[known(LOCAL_ENVIRONMENT, "Local", &[])],
                LOCAL_ENVIRONMENT,
                &row(project("p", "r")),
                true,
                false,
            ),
            active: LOCAL_ENVIRONMENT.to_owned(),
        };
        assert!(!machines.is_shown());
        machines.list[0].primary = false;
        assert!(machines.is_shown());
    }

    #[test]
    fn cycling_goes_round_the_machines() {
        let machine = |id: &str| Machine {
            id: id.to_owned(),
            label: id.to_owned(),
            primary: false,
            kind: String::new(),
            project_id: None,
        };
        let mut machines = Machines {
            list: vec![machine("a"), machine("b")],
            active: "a".to_owned(),
        };
        assert_eq!(machines.next().map(|next| next.id.as_str()), Some("b"));
        machines.active = "b".to_owned();
        assert_eq!(machines.next().map(|next| next.id.as_str()), Some("a"));
        assert_eq!(Machines::default().next(), None);
    }
}
