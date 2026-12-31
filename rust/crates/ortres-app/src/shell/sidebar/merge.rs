//! The projects and threads of every environment as one list.

use std::collections::HashMap;
use std::sync::Arc;

use ortres_client::store::{OlderSettled, ShellSnapshot, ShellState, ShellStatus};
use serde_json::Value;

use crate::live::EnvironmentView;

/// Where the rows of a merged list came from. The first environment is the app's own.
#[derive(Default)]
pub struct Sources {
    views: Vec<Source>,
    /// The environment of each project and thread id.
    owners: HashMap<String, usize>,
}

struct Source {
    id: String,
    label: Option<String>,
    shell: Option<Arc<ShellState>>,
    config: Option<Arc<Value>>,
}

fn same<T>(a: &Option<Arc<T>>, b: &Option<Arc<T>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

impl Sources {
    /// Takes in what the environments have now. `false` when none of it is new. A configuration
    /// stays while its connection is away, as the rows do.
    pub fn update(&mut self, views: Vec<EnvironmentView>) -> bool {
        let unchanged = views.len() == self.views.len()
            && views.iter().zip(&self.views).all(|(new, old)| {
                new.id == old.id
                    && same(&new.shell, &old.shell)
                    && (new.config.is_none() || same(&new.config, &old.config))
            });
        if unchanged {
            return false;
        }
        let mut old: HashMap<String, Source> = self
            .views
            .drain(..)
            .map(|source| (source.id.clone(), source))
            .collect();
        self.views = views
            .into_iter()
            .map(|view| {
                let held = old.remove(&view.id);
                Source {
                    label: view
                        .label
                        .or_else(|| held.as_ref().and_then(|it| it.label.clone())),
                    config: view.config.or_else(|| held.and_then(|it| it.config)),
                    id: view.id,
                    shell: view.shell,
                }
            })
            .collect();
        self.owners.clear();
        for (at, source) in self.views.iter().enumerate() {
            let snapshot = source.shell.as_ref().and_then(|it| it.snapshot.as_ref());
            let rows = snapshot
                .into_iter()
                .flat_map(|it| it.projects.iter().chain(it.threads.iter()));
            for row in rows {
                self.owners.entry(row.id().to_owned()).or_insert(at);
            }
        }
        true
    }

    /// All shells as one; a lone environment's own, untouched.
    pub fn shell(&self) -> Option<Arc<ShellState>> {
        if let [only] = self.views.as_slice() {
            return only.shell.clone();
        }
        let shells: Vec<&Arc<ShellState>> = self
            .views
            .iter()
            .filter_map(|source| source.shell.as_ref())
            .collect();
        let first = shells.first()?;
        let snapshots: Vec<&ShellSnapshot> = shells
            .iter()
            .filter_map(|shell| shell.snapshot.as_ref())
            .collect();
        if snapshots.is_empty() {
            return Some(Arc::clone(first));
        }
        let mut older: Option<OlderSettled> = None;
        for held in snapshots
            .iter()
            .filter_map(|it| it.older_settled.as_deref())
        {
            match &mut older {
                None => older = Some(held.clone()),
                Some(all) => {
                    all.counts.extend(held.counts.clone());
                    all.cursors.extend(held.cursors.clone());
                }
            }
        }
        let live = shells.iter().any(|shell| shell.status == ShellStatus::Live);
        Some(Arc::new(ShellState {
            snapshot: Some(ShellSnapshot {
                sequence: snapshots.iter().map(|it| it.sequence).sum(),
                projects: Arc::new(
                    snapshots
                        .iter()
                        .flat_map(|it| it.projects.iter().cloned())
                        .collect(),
                ),
                threads: Arc::new(
                    snapshots
                        .iter()
                        .flat_map(|it| it.threads.iter().cloned())
                        .collect(),
                ),
                older_settled: older.map(Arc::new),
                removals: snapshots.iter().map(|it| it.removals).sum(),
            }),
            status: if live {
                ShellStatus::Live
            } else {
                first.status
            },
            error: None,
        }))
    }

    pub fn own_config(&self) -> Option<Arc<Value>> {
        self.views.first()?.config.clone()
    }

    fn owner(&self, id: &str) -> Option<&Source> {
        self.views.get(*self.owners.get(id)?)
    }

    /// The environment of a project or thread.
    pub fn environment_of(&self, id: &str) -> Option<&str> {
        self.owner(id).map(|source| source.id.as_str())
    }

    pub fn config_of(&self, id: &str) -> Option<&Value> {
        self.owner(id)?.config.as_deref()
    }

    /// The name of the machine of a row that is not on the app's own.
    pub fn machine_of(&self, id: &str) -> Option<&str> {
        let at = *self.owners.get(id)?;
        let source = self.views.get(at).filter(|_| at > 0)?;
        Some(source.label.as_deref().unwrap_or(&source.id))
    }

    pub fn ids(&self) -> Vec<String> {
        self.views.iter().map(|source| source.id.clone()).collect()
    }

    /// The snapshot of each environment that has one, under its id.
    pub fn snapshots(&self) -> impl Iterator<Item = (&str, &ShellSnapshot)> {
        self.views.iter().filter_map(|source| {
            let snapshot = source.shell.as_ref()?.snapshot.as_ref()?;
            Some((source.id.as_str(), snapshot))
        })
    }
}
