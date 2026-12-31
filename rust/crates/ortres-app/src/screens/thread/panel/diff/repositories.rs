//! The repositories a thread can read Git changes of (`threadRepositories.ts`): the ones it
//! changed first, then the rest of its task folder, or of the project's tracked folders.

use std::collections::HashMap;

use ortres_client::store::Rows;
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repository {
    /// Its stable identity.
    pub path: String,
    pub name: String,
    /// The folder Git runs in.
    pub cwd: String,
}

/// `threadChangedRepositories`: by name, and the one changed last first.
fn changed(checkpoints: &Rows, scopes: &Rows) -> Vec<Repository> {
    let mut last: HashMap<&str, u64> = HashMap::new();
    for checkpoint in checkpoints.iter() {
        if checkpoint.str("runId").is_none() {
            continue;
        }
        let Some(scope) = checkpoint.str("scopeId") else {
            continue;
        };
        let at = checkpoint.value()["ordinalWithinScope"].as_u64();
        let held = last.entry(scope).or_default();
        *held = (*held).max(at.unwrap_or_default() + 1);
    }
    let mut found: Vec<(u64, Repository)> = scopes
        .iter()
        .filter_map(|scope| {
            let path = scope.str("repositoryPath")?;
            let cwd = scope.str("cwd")?;
            let folder = cwd.rsplit(['/', '\\']).find(|part| !part.is_empty());
            let name = scope.str("label").or(folder).unwrap_or(cwd);
            let repository = Repository {
                path: path.to_owned(),
                name: name.to_owned(),
                cwd: cwd.to_owned(),
            };
            Some((
                last.get(scope.id()).copied().unwrap_or_default(),
                repository,
            ))
        })
        .collect();
    found.sort_by(|(_, a), (_, b)| {
        (a.name.to_lowercase(), &a.path).cmp(&(b.name.to_lowercase(), &b.path))
    });
    found.sort_by(|(a, _), (b, _)| b.cmp(a));
    found
        .into_iter()
        .map(|(_, repository)| repository)
        .collect()
}

/// What the server told about the folders: a task folder for a thread in its own worktree, the
/// project's folders for one in the project folder.
#[derive(Clone, Debug, Default)]
pub struct Reached {
    pub task_folder: Value,
    pub folders: Value,
}

fn reached(told: &Reached, thread_cwd: &str) -> Vec<Repository> {
    let repository = |path: Option<&str>, name: Option<&str>, cwd: Option<&str>| {
        Some(Repository {
            path: path?.to_owned(),
            name: name?.to_owned(),
            cwd: cwd?.to_owned(),
        })
    };
    if let Some(held) = told.task_folder["repositories"].as_array() {
        return held
            .iter()
            .filter_map(|it| {
                repository(
                    it["repositoryPath"].as_str(),
                    it["name"].as_str(),
                    it["worktreePath"].as_str(),
                )
            })
            .collect();
    }
    let folders = told.folders.as_array().into_iter().flatten();
    folders
        .filter(|it| it["state"] == "git" && it["path"].as_str() != Some(thread_cwd))
        .filter_map(|it| {
            let path = it["path"].as_str();
            repository(path, it["name"].as_str(), path)
        })
        .collect()
}

/// `threadGitRepositories`
pub fn listed(
    checkpoints: &Rows,
    scopes: &Rows,
    told: &Reached,
    thread_cwd: &str,
) -> Vec<Repository> {
    let changed = changed(checkpoints, scopes);
    let reached = reached(told, thread_cwd);
    if reached.is_empty() {
        return changed;
    }
    // A checkpoint scope keeps the folder it was captured in, which a moved thread has left.
    let mut all: Vec<Repository> = changed
        .into_iter()
        .map(|it| {
            let now = reached.iter().find(|held| held.path == it.path);
            now.cloned().unwrap_or(it)
        })
        .collect();
    for repository in reached {
        if !all.iter().any(|held| held.path == repository.path) {
            all.push(repository);
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::super::turns::tests::rows;
    use super::*;

    #[test]
    fn lists_the_changed_repositories_first() {
        let scopes = rows(vec![
            json!({"id": "root", "cwd": "/work"}),
            json!({"id": "a", "cwd": "/old/api", "repositoryPath": "/api"}),
            json!({"id": "w", "cwd": "/old/web", "repositoryPath": "/web", "label": "Site"}),
        ]);
        let checkpoints = rows(vec![
            json!({"id": "1", "runId": "r", "scopeId": "w", "ordinalWithinScope": 2}),
            json!({"id": "2", "runId": "r", "scopeId": "a", "ordinalWithinScope": 1}),
        ]);
        let told = Reached {
            task_folder: json!({"repositories": [
                {"repositoryPath": "/api", "name": "api", "worktreePath": "/task/api"},
                {"repositoryPath": "/docs", "name": "docs", "worktreePath": "/task/docs"}]}),
            ..Reached::default()
        };
        let listed = listed(&checkpoints, &scopes, &told, "/task");
        let shown: Vec<(&str, &str)> = listed.iter().map(|it| (&*it.name, &*it.cwd)).collect();
        assert_eq!(
            shown,
            [
                ("Site", "/old/web"),
                ("api", "/task/api"),
                ("docs", "/task/docs")
            ]
        );
    }
}
