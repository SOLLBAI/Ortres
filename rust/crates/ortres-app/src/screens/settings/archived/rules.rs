//! Which archived threads the page lists and in what order: the grouping of
//! `ArchivedThreadsPanel.tsx` and the filter of `archivedThreads.ts`.

use std::collections::HashSet;

use ortres_client::thread_tag_filter::{
    FilterableLineage, FilterableThread, ScopedThreadRef, TagFilteredEnvironment,
    hidden_thread_keys, thread_key,
};
use ortres_shared::date_parse::date_parse;
use serde_json::Value;

/// What one environment answered, with what decides about it.
pub struct Page<'a> {
    pub key: &'a str,
    pub label: &'a str,
    /// `orchestration.getArchivedShellSnapshot`; `None` until it answered.
    pub snapshot: Option<&'a Value>,
    pub hidden_tags: Option<Vec<String>>,
    /// The threads that are not archived.
    pub live: Vec<FilterableThread>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thread {
    /// The connection the thread belongs to.
    pub key: String,
    pub id: String,
    pub title: String,
    /// Named when the page lists threads of several environments.
    pub environment: Option<String>,
    pub archived_at: i64,
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub id: String,
    pub title: String,
    pub threads: Vec<Thread>,
}

/// `hiddenThreadTagsAtom`: `None` while the filter is off.
pub fn hidden_tags(settings: &Value) -> Option<Vec<String>> {
    if settings["hideTaggedThreads"] != true {
        return None;
    }
    let tags = settings["hiddenThreadTags"].as_array()?;
    let tags = tags.iter().filter_map(Value::as_str).map(str::trim);
    let tags: Vec<String> = tags
        .filter(|tag| !tag.is_empty())
        .map(str::to_owned)
        .collect();
    (!tags.is_empty()).then_some(tags)
}

pub fn filterable(thread: &Value) -> FilterableThread {
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let lineage = &thread["lineage"];
    let delegated = &thread["delegatedFrom"];
    let tags = thread["tags"].as_array().map(|tags| {
        let tags = tags.iter().filter_map(Value::as_str);
        tags.map(str::to_owned).collect()
    });
    FilterableThread {
        id: text(&thread["id"]).unwrap_or_default(),
        lineage: FilterableLineage {
            parent_thread_id: text(&lineage["parentThreadId"]),
            relationship_to_parent: text(&lineage["relationshipToParent"]),
            side_chat: lineage["sideChat"].as_bool(),
            workflow_step: lineage["workflowStep"].as_bool(),
        },
        tags,
        delegated_from: text(&delegated["environmentId"])
            .zip(text(&delegated["threadId"]))
            .map(|(environment_id, thread_id)| ScopedThreadRef {
                environment_id,
                thread_id,
            }),
    }
}

fn hidden(pages: &[Page]) -> HashSet<String> {
    let environments = |threads: &dyn Fn(&Page) -> Vec<FilterableThread>| {
        let of = |page: &Page| TagFilteredEnvironment {
            environment_id: page.key.to_owned(),
            threads: threads(page),
            hidden_tags: page.hidden_tags.clone(),
        };
        pages.iter().map(of).collect::<Vec<_>>()
    };
    let hiding = pages.iter().any(|page| page.hidden_tags.is_some());
    if !hiding {
        return HashSet::new();
    }
    let live = environments(&|page| page.live.clone());
    let hidden_live = hidden_thread_keys(&live, &HashSet::new(), &HashSet::new(), None);
    let loaded = live
        .iter()
        .flat_map(|it| {
            let key = |thread: &FilterableThread| thread_key(&it.environment_id, &thread.id);
            it.threads.iter().map(key)
        })
        .collect();
    let archived = environments(&|page| rows(page, "threads").iter().map(filterable).collect());
    hidden_thread_keys(&archived, &hidden_live, &loaded, Some(hiding))
}

fn rows<'a>(page: &Page<'a>, list: &str) -> &'a [Value] {
    let rows = page.snapshot.and_then(|snapshot| snapshot[list].as_array());
    rows.map_or(&[], Vec::as_slice)
}

/// The newest archived threads first, under their projects in the order of the server.
pub fn groups(pages: &[Page]) -> Vec<Group> {
    let hidden = hidden(pages);
    let mut groups = Vec::new();
    for page in pages {
        for project in rows(page, "projects") {
            let Some(id) = project["id"].as_str() else {
                continue;
            };
            let mut threads: Vec<Thread> = rows(page, "threads")
                .iter()
                .filter(|thread| thread["projectId"] == id)
                .filter_map(|thread| read(page, thread))
                .filter(|thread| !hidden.contains(&thread_key(page.key, &thread.id)))
                .collect();
            if threads.is_empty() {
                continue;
            }
            threads.sort_by(|left, right| {
                let newest = right.archived_at.cmp(&left.archived_at);
                newest.then_with(|| right.id.cmp(&left.id))
            });
            groups.push((
                page.label,
                Group {
                    id: format!("{}:{id}", page.key),
                    title: project["title"].as_str().unwrap_or_default().to_owned(),
                    threads,
                },
            ));
        }
    }
    let environments: HashSet<String> = groups
        .iter()
        .flat_map(|(_, group)| group.threads.first())
        .map(|thread| thread.key.clone())
        .collect();
    let is_named = environments.len() > 1;
    groups
        .into_iter()
        .map(|(label, mut group)| {
            for thread in &mut group.threads {
                thread.environment = is_named.then(|| label.to_owned());
            }
            group
        })
        .collect()
}

fn read(page: &Page, thread: &Value) -> Option<Thread> {
    let time = |key: &str| thread[key].as_str().and_then(date_parse);
    let created_at = time("createdAt").unwrap_or_default();
    Some(Thread {
        key: page.key.to_owned(),
        id: thread["id"].as_str()?.to_owned(),
        title: thread["title"].as_str().unwrap_or_default().to_owned(),
        environment: None,
        archived_at: time("archivedAt").unwrap_or(created_at),
        created_at,
    })
}
