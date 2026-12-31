//! The terminals of a thread in their groups: a group is what is shown side by side or stacked
//! (`terminalUiStateStore.ts`).

use serde_json::Value;

/// `MAX_TERMINALS_PER_GROUP`
pub const MAX_PER_GROUP: usize = 4;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Group {
    pub ids: Vec<String>,
    /// One above the other rather than side by side.
    pub vertical: bool,
}

#[derive(Debug, Default)]
pub struct Groups {
    pub groups: Vec<Group>,
    pub active: Option<String>,
}

impl Groups {
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.groups
            .iter()
            .flat_map(|group| group.ids.iter().map(String::as_str))
    }

    pub fn len(&self) -> usize {
        self.ids().count()
    }

    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    pub fn contains(&self, id: &str) -> bool {
        self.ids().any(|held| held == id)
    }

    /// The group in front.
    pub fn shown(&self) -> Option<&Group> {
        let active = self.active.as_deref()?;
        self.groups
            .iter()
            .find(|group| group.ids.iter().any(|id| id == active))
    }

    pub fn activate(&mut self, id: &str) {
        if self.contains(id) {
            self.active = Some(id.to_owned());
        }
    }

    /// A group of its own, without taking the front unless nothing has it.
    fn keep(&mut self, id: String) {
        if !self.contains(&id) {
            self.active.get_or_insert_with(|| id.clone());
            self.groups.push(Group {
                ids: vec![id],
                vertical: false,
            });
        }
    }

    pub fn open(&mut self, id: String) {
        self.keep(id.clone());
        self.activate(&id);
    }

    pub fn can_split(&self) -> bool {
        self.shown()
            .is_some_and(|group| group.ids.len() < MAX_PER_GROUP)
    }

    /// Puts a new terminal beside or under the one in front.
    pub fn split(&mut self, id: String, vertical: bool) {
        if !self.can_split() {
            return;
        }
        let Some(active) = self.active.clone() else {
            return;
        };
        for group in &mut self.groups {
            if let Some(index) = group.ids.iter().position(|held| *held == active) {
                group.ids.insert(index + 1, id.clone());
                group.vertical = vertical;
                self.active = Some(id);
                return;
            }
        }
    }

    pub fn remove(&mut self, id: &str) {
        let order: Vec<String> = self.ids().map(str::to_owned).collect();
        let Some(index) = order.iter().position(|held| held == id) else {
            return;
        };
        for group in &mut self.groups {
            group.ids.retain(|held| held != id);
        }
        self.groups.retain(|group| !group.ids.is_empty());
        if self.active.as_deref() == Some(id) {
            let next = order
                .get(index + 1)
                .or_else(|| index.checked_sub(1).and_then(|before| order.get(before)));
            self.active = next.cloned();
        }
    }

    /// Takes in one event of `subscribeTerminalMetadata`. One that something else opens after
    /// the list came, such as a project action, takes the front.
    pub fn apply(&mut self, thread_id: &str, event: &Value, listed: bool) {
        let own = |terminal: &Value| {
            let id = terminal["terminalId"].as_str()?;
            (terminal["threadId"] == thread_id).then(|| id.to_owned())
        };
        match event["type"].as_str().unwrap_or_default() {
            "snapshot" => {
                let terminals = event["terminals"].as_array().into_iter().flatten();
                for id in terminals.filter_map(own) {
                    self.keep(id);
                }
            }
            "upsert" => {
                if let Some(id) = own(&event["terminal"])
                    && !self.contains(&id)
                {
                    if listed {
                        self.open(id);
                    } else {
                        self.keep(id);
                    }
                }
            }
            "remove" if event["threadId"] == thread_id => {
                self.remove(event["terminalId"].as_str().unwrap_or_default());
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;

    #[test]
    fn follows_the_servers_list_of_this_thread() {
        let terminal = |thread: &str, id: &str| json!({ "threadId": thread, "terminalId": id });
        let mut groups = Groups::default();
        let snapshot = json!({
            "type": "snapshot",
            "terminals": [terminal("thread-1", "term-1"), terminal("thread-2", "term-1")],
        });
        groups.apply("thread-1", &snapshot, false);
        assert_eq!(groups.len(), 1);
        let upsert = json!({ "type": "upsert", "terminal": terminal("thread-1", "term-2") });
        groups.apply("thread-1", &upsert, true);
        assert_eq!(groups.active.as_deref(), Some("term-2"));
        let gone = json!({ "type": "remove", "threadId": "thread-1", "terminalId": "term-2" });
        groups.apply("thread-1", &gone, true);
        assert_eq!(
            (groups.len(), groups.active.as_deref()),
            (1, Some("term-1"))
        );
    }

    #[test]
    fn splits_the_group_in_front_up_to_four() {
        let mut groups = Groups::default();
        groups.open("term-1".to_owned());
        for number in 2..=6 {
            groups.split(format!("term-{number}"), true);
        }
        assert_eq!(groups.len(), MAX_PER_GROUP);
        assert!(groups.shown().is_some_and(|group| group.vertical));
        groups.open("term-9".to_owned());
        assert_eq!(groups.groups.len(), 2);
        groups.remove("term-9");
        assert_eq!(groups.active.as_deref(), Some("term-4"));
    }
}
