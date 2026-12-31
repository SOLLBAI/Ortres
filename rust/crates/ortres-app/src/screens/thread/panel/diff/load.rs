//! What the diff tab asks the server for (`useCheckpointDiff` in `apps/web/src/state/queries.ts`
//! and `reviewEnvironment.diffPreview`), and how it reads the answer.

use std::collections::HashMap;

use serde_json::{Value, json};

use super::patch::{Change, Document, File, Section};
use super::tool_call;
use super::turns::Turn;
use crate::screens::thread::page::ToolDiff;

/// What the diff tab compares.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Selection {
    /// The branch against its base.
    #[default]
    Branch,
    Uncommitted,
    /// A turn, by its run.
    Turn(String),
    Commit(String),
    /// What one step of the agent changed.
    Tool(ToolDiff),
}

/// One diff the server can be asked for. The same target gives the same diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Turn {
        run: String,
        from: u64,
        to: u64,
        ignore_whitespace: bool,
        revision: String,
        /// The one repository to show, by its path; `""` is the thread's own folder.
        repository: Option<String>,
    },
    Tool {
        diff: ToolDiff,
        /// The thread's folder, from which the files are named.
        root: Option<String>,
    },
    Git {
        selection: Selection,
        cwd: String,
        base: Option<String>,
        ignore_whitespace: bool,
    },
}

/// A diff as the server sent it, read into files.
#[derive(Clone, Debug, Default)]
pub struct Loaded {
    pub document: Document,
    /// The branches or commits it compares.
    pub base: Option<String>,
    pub head: Option<String>,
    pub commit_subject: Option<String>,
    /// What the step recorded when it recorded no diff.
    pub content: Vec<(&'static str, String)>,
    /// The files the step changed; more than the diff has when the record left some out.
    pub recorded_files: usize,
    /// The folders a turn changed, when one of them is a tracked repository.
    pub repositories: Vec<Part>,
    /// How to read one file's patch, when the answer only listed the files.
    pub deferred: Option<Deferred>,
}

/// A comparison whose patches are read file by file (`useReviewFilePatches`).
#[derive(Clone, Debug)]
pub struct Deferred {
    request: Value,
    /// What the server calls each file, by its path.
    files: HashMap<String, Value>,
}

impl Deferred {
    /// The payload of `review.getDiffPreview` for the file at `path`.
    pub fn request(&self, path: &str) -> Option<Value> {
        let mut payload = self.request.clone();
        payload["file"] = self.files.get(path)?.clone();
        Some(payload)
    }
}

/// The answer to [`Deferred::request`]: the file's patch, and whether it was cut.
pub fn read_patch(mut reply: Value, request: &Value) -> Option<(Document, bool)> {
    let kind = &request["file"]["sourceKind"];
    let source = reply
        .get_mut("sources")?
        .as_array_mut()?
        .iter_mut()
        .find(|source| source["kind"] == *kind)?;
    let truncated = source["truncated"].as_bool().unwrap_or(false);
    let document = Document::read(vec![Section {
        folder: String::new(),
        patch: take_text(source, "diff")?,
    }]);
    Some((document, truncated))
}

/// The files of a source that sent no patch, or a cut one, and what names each to the server.
fn listed(source: &Value, kind: &str) -> Option<(Vec<File>, HashMap<String, Value>)> {
    let mut files = Vec::new();
    let mut named = HashMap::new();
    for file in source["files"].as_array()? {
        let path = file["path"].as_str()?.to_owned();
        let previous = file["previousPath"].as_str().map(str::to_owned);
        let change = match file["changeType"].as_str() {
            Some("new") => Change::Added,
            Some("deleted") => Change::Deleted,
            Some("rename-pure" | "rename-changed") => Change::Renamed,
            Some(_) => Change::Modified,
            None if previous.is_some() => Change::Renamed,
            None => Change::Modified,
        };
        let mut name = json!({"path": path, "previousPath": previous, "sourceKind": kind});
        if let Some(change) = file.get("changeType") {
            name["changeType"] = change.clone();
        }
        named.insert(path.clone(), name);
        files.push(File {
            path,
            previous,
            change,
            added: file["additions"].as_u64().unwrap_or(0),
            removed: file["deletions"].as_u64().unwrap_or(0),
            ..File::default()
        });
    }
    (!files.is_empty()).then_some((files, named))
}

/// The patch of one folder in a turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    /// The repository's path; `""` is the thread's own folder.
    pub key: String,
    pub name: String,
    pub folder: String,
}

impl Target {
    /// `None` when no turn has finished. A turn that is gone gives the latest one.
    pub fn turn(run: &str, turns: &[Turn], ignore_whitespace: bool) -> Option<Self> {
        let turn = turns
            .iter()
            .find(|turn| turn.run == run)
            .or(turns.first())?;
        Some(Self::Turn {
            run: turn.run.clone(),
            from: turn.count.saturating_sub(1),
            to: turn.count,
            ignore_whitespace,
            revision: turn.revision.clone(),
            repository: None,
        })
    }

    /// The method and its payload. The web app asks for the first turn as the whole thread up
    /// to it, which is the same.
    pub fn request(&self, thread_id: &str) -> (&'static str, Value) {
        match self {
            Self::Turn {
                from,
                to,
                ignore_whitespace,
                ..
            } => {
                let mut payload = json!({
                    "threadId": thread_id,
                    "toTurnCount": to,
                    "ignoreWhitespace": ignore_whitespace,
                });
                if *from == 0 {
                    return ("orchestration.getFullThreadDiff", payload);
                }
                payload["fromTurnCount"] = (*from).into();
                ("orchestration.getTurnDiff", payload)
            }
            Self::Tool { diff, .. } => (
                "orchestration.getTurnItem",
                json!({
                    "threadId": diff.thread,
                    "itemId": diff.item,
                    "revision": diff.revision,
                }),
            ),
            Self::Git {
                selection,
                cwd,
                base,
                ignore_whitespace,
            } => {
                // The patches of the files are asked for one by one, as they come into view.
                let mut payload = json!({
                    "cwd": cwd,
                    "ignoreWhitespace": ignore_whitespace,
                    "metadataOnly": true,
                });
                if let Some(base) = base {
                    payload["baseRef"] = json!(base);
                }
                match selection {
                    Selection::Commit(sha) => payload["commitSha"] = json!(sha),
                    Selection::Uncommitted => payload["sourceKind"] = json!("working-tree"),
                    _ => payload["sourceKind"] = json!("branch-range"),
                }
                ("review.getDiffPreview", payload)
            }
        }
    }

    /// Reads an answer. Slow for a large diff: never call it while drawing.
    pub fn read(&self, reply: Value) -> Option<Loaded> {
        let (selection, cwd, base_ref, ignore_whitespace) = match self {
            Self::Turn { repository, .. } => {
                let (sections, repositories) = turn_sections(reply, repository.as_deref())?;
                return Some(Loaded {
                    document: Document::read(sections),
                    repositories,
                    ..Loaded::default()
                });
            }
            Self::Tool { root, .. } => return tool_call::read(&reply, root.as_deref()),
            Self::Git {
                selection,
                cwd,
                base,
                ignore_whitespace,
            } => (selection, cwd, base, ignore_whitespace),
        };
        let kind = match selection {
            Selection::Commit(_) => "commit",
            Selection::Uncommitted => "working-tree",
            _ => "branch-range",
        };
        let mut reply = reply;
        let source = reply
            .get_mut("sources")?
            .as_array_mut()?
            .iter_mut()
            .find(|source| source["kind"] == kind);
        // Without a source there is nothing to compare, which is no failure.
        let Some(source) = source else {
            return Some(Loaded::default());
        };
        let text = |key: &str| source.get(key).and_then(Value::as_str).map(str::to_owned);
        let (base, head) = (text("baseRef"), text("headRef"));
        let commit_subject = text("commitSubject");
        let truncated = source["truncated"].as_bool().unwrap_or(false);
        let deferred = truncated || source["patchesDeferred"].as_bool().unwrap_or(false);
        if let Some((files, named)) = deferred.then(|| listed(source, kind)).flatten() {
            let mut request = json!({ "cwd": cwd, "ignoreWhitespace": ignore_whitespace });
            let against = match selection {
                Selection::Commit(_) => base_ref.clone(),
                _ => base.clone().or_else(|| base_ref.clone()),
            };
            if let Some(against) = against {
                request["baseRef"] = json!(against);
            }
            if matches!(selection, Selection::Commit(_)) {
                request["commitSha"] = source["id"].take();
            }
            if let Some(merge_base) = source.get("mergeBase") {
                request["mergeBase"] = merge_base.clone();
            }
            return Some(Loaded {
                document: Document::listed(files),
                base,
                head,
                commit_subject,
                deferred: Some(Deferred {
                    request,
                    files: named,
                }),
                ..Loaded::default()
            });
        }
        let mut document = Document::read(vec![Section {
            folder: String::new(),
            patch: take_text(source, "diff")?,
        }]);
        document.truncated |= truncated;
        Some(Loaded {
            document,
            base,
            head,
            commit_subject,
            ..Loaded::default()
        })
    }
}

fn take_text(value: &mut Value, key: &str) -> Option<String> {
    match value.get_mut(key)?.take() {
        Value::String(text) => Some(text),
        _ => None,
    }
}

/// `turnDiffSections`: the thread folder's patch, then each tracked repository's, and what can
/// be chosen of them. A choice that changed nothing shows all.
fn turn_sections(mut reply: Value, chosen: Option<&str>) -> Option<(Vec<Section>, Vec<Part>)> {
    let root = take_text(&mut reply, "diff")?;
    let mut sections = vec![(String::new(), String::new(), String::new(), root)];
    if let Some(Value::Array(repositories)) = reply.get_mut("repositories") {
        for repository in repositories {
            let folder = take_text(repository, "relativePath")?;
            let key = take_text(repository, "repositoryPath").unwrap_or_default();
            let name = take_text(repository, "name").unwrap_or_else(|| folder.clone());
            sections.push((key, name, folder, take_text(repository, "diff")?));
        }
    }
    let changed = |patch: &str| !patch.trim().is_empty();
    let mut parts: Vec<Part> = sections
        .iter()
        .filter(|(_, _, _, patch)| changed(patch))
        .map(|(key, name, folder, _)| Part {
            key: key.clone(),
            name: name.clone(),
            folder: folder.clone(),
        })
        .collect();
    // Without a repository there is the one patch and nothing to choose.
    if parts.iter().all(|part| part.key.is_empty()) {
        parts.clear();
    }
    let chosen = chosen.filter(|chosen| parts.iter().any(|part| part.key == *chosen));
    let sections = sections
        .into_iter()
        .filter(|(key, ..)| chosen.is_none_or(|chosen| key == chosen))
        .map(|(_, _, folder, patch)| Section { folder, patch })
        .collect();
    Some((sections, parts))
}

/// A commit of the branch, from `review.getBranchCommits`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub sha: String,
    pub subject: String,
    pub committed_at: String,
}

/// The commits, and whether older ones were left out.
pub fn read_commits(reply: &Value) -> (Vec<Commit>, bool) {
    let commits = reply["commits"].as_array().into_iter().flatten();
    let commits = commits
        .filter_map(|commit| {
            Some(Commit {
                sha: commit["sha"].as_str()?.to_owned(),
                subject: commit["subject"].as_str()?.to_owned(),
                committed_at: commit["committedAt"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            })
        })
        .collect();
    (commits, reply["truncated"].as_bool().unwrap_or(false))
}

/// The names of `vcs.listRefs`, each once.
pub fn read_refs(reply: &Value) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for name in reply["refs"].as_array().into_iter().flatten() {
        if let Some(name) = name["name"].as_str()
            && !names.iter().any(|held| held == name)
        {
            names.push(name.to_owned());
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::super::patch::tests::edit;
    use super::super::turns::tests::{checkpoint, rows};
    use super::super::turns::turns;
    use super::*;

    #[test]
    fn asks_for_one_turn() {
        let turns = turns(
            &rows(vec![
                checkpoint("a", 1),
                checkpoint("b", 2),
                checkpoint("c", 3),
            ]),
            &rows(Vec::new()),
        );
        let ask = |run: &str| Target::turn(run, &turns, true).unwrap().request("t");
        assert_eq!(
            ask("a"),
            (
                "orchestration.getFullThreadDiff",
                json!({"threadId": "t", "toTurnCount": 1, "ignoreWhitespace": true})
            )
        );
        let last = json!({"threadId": "t", "fromTurnCount": 2, "toTurnCount": 3,
            "ignoreWhitespace": true});
        assert_eq!(ask("c"), ("orchestration.getTurnDiff", last.clone()));
        assert_eq!(ask("gone"), ("orchestration.getTurnDiff", last));
        assert_eq!(Target::turn("a", &[], true), None);
    }

    #[test]
    fn asks_git_for_the_chosen_changes() {
        let ask = |selection: Selection, base: Option<&str>| {
            let target = Target::Git {
                selection,
                cwd: "/work".into(),
                base: base.map(str::to_owned),
                ignore_whitespace: false,
            };
            target.request("t").1
        };
        assert_eq!(
            ask(Selection::Branch, Some("main")),
            json!({"cwd": "/work", "ignoreWhitespace": false, "metadataOnly": true,
                "baseRef": "main", "sourceKind": "branch-range"})
        );
        assert_eq!(
            ask(Selection::Uncommitted, None),
            json!({"cwd": "/work", "ignoreWhitespace": false, "metadataOnly": true,
                "sourceKind": "working-tree"})
        );
        assert_eq!(
            ask(Selection::Commit("abc".into()), None),
            json!({"cwd": "/work", "ignoreWhitespace": false, "metadataOnly": true,
                "commitSha": "abc"})
        );
    }

    #[test]
    fn reads_the_patches_of_every_repository() {
        let target = Target::Turn {
            run: "a".into(),
            from: 0,
            to: 1,
            ignore_whitespace: true,
            revision: String::new(),
            repository: None,
        };
        let reply = json!({"threadId": "t", "fromTurnCount": 0, "toTurnCount": 1,
            "diff": edit("a.rs", "x"),
            "repositories": [{"name": "Api", "repositoryPath": "/api", "relativePath": "../api",
                "diff": edit("b.rs", "x")}]});
        let loaded = target.read(reply).unwrap();
        let mut paths: Vec<_> = loaded.document.files.iter().map(|it| &*it.path).collect();
        paths.sort_unstable();
        assert_eq!(paths, ["../api/b.rs", "a.rs"]);
        let parts: Vec<_> = loaded.repositories.iter().map(|it| &*it.key).collect();
        assert_eq!(parts, ["", "/api"]);
        assert!(target.read(json!({"diff": 1})).is_none());
    }

    #[test]
    fn reads_the_source_it_asked_for() {
        let target = |selection: Selection| Target::Git {
            selection,
            cwd: "/work".into(),
            base: None,
            ignore_whitespace: true,
        };
        let reply = json!({"cwd": "/work", "sources": [
            {"kind": "working-tree", "diff": edit("a.rs", "x"), "truncated": true,
                "baseRef": null, "headRef": null},
            {"kind": "branch-range", "diff": "", "truncated": false,
                "baseRef": "main", "headRef": "topic"}]});
        let changed = target(Selection::Uncommitted).read(reply.clone()).unwrap();
        assert_eq!(changed.document.files.len(), 1);
        assert!(changed.document.truncated);
        let branch = target(Selection::Branch).read(reply.clone()).unwrap();
        assert!(branch.document.files.is_empty());
        assert_eq!(branch.base.as_deref(), Some("main"));
        let commit = target(Selection::Commit("a".into())).read(reply).unwrap();
        assert!(commit.document.files.is_empty());
        assert!(target(Selection::Branch).read(json!({})).is_none());
    }

    #[test]
    fn reads_commits_and_refs() {
        let commits = json!({"commits": [{"sha": "abc", "subject": "fix: a", "committedAt": "x"},
            {"sha": 1}], "truncated": true});
        assert_eq!(
            read_commits(&commits),
            (
                vec![Commit {
                    sha: "abc".into(),
                    subject: "fix: a".into(),
                    committed_at: "x".into(),
                }],
                true
            )
        );
        let refs = json!({"refs": [{"name": "main"}, {"name": "main"}, {"name": "origin/main"}]});
        assert_eq!(read_refs(&refs), ["main", "origin/main"]);
    }
}
