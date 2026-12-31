//! What the file explorer knows about a project: the folders read so far, and the rows they
//! make (`apps/web/src/components/files/projectFilesQueryState.ts`).

use std::collections::{HashMap, HashSet};

use serde_json::Value;

/// A file or folder, as `projects.listEntries` and `projects.searchEntries` send it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub is_folder: bool,
    /// Git ignores it.
    pub ignored: bool,
}

impl Entry {
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    fn parent(&self) -> &str {
        self.path.rsplit_once('/').map_or("", |(parent, _)| parent)
    }
}

/// The entries of an answer, and whether some were left out.
pub fn read_entries(reply: &Value) -> Option<(Vec<Entry>, bool)> {
    let entries = reply["entries"].as_array()?.iter();
    let entries = entries
        .filter_map(|entry| {
            Some(Entry {
                path: entry["path"].as_str()?.to_owned(),
                is_folder: entry["kind"] == "directory",
                ignored: entry["ignored"].as_bool().unwrap_or(false),
            })
        })
        .collect();
    Some((entries, reply["truncated"].as_bool().unwrap_or(false)))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub depth: usize,
    pub name: String,
    pub entry: Entry,
    /// Whether a folder is open; `None` for a file.
    pub open: Option<bool>,
}

/// The folders read so far. The project itself has the path `""`.
#[derive(Clone, Debug, Default)]
pub struct Tree {
    children: HashMap<String, Vec<Entry>>,
    pub open: HashSet<String>,
    pub loading: HashSet<String>,
}

impl Tree {
    pub fn is_read(&self, folder: &str) -> bool {
        self.children.contains_key(folder)
    }

    /// Keeps what a folder holds. The server may send more than was asked for.
    pub fn read(&mut self, folder: &str, entries: Vec<Entry>) {
        self.loading.remove(folder);
        let mut held: Vec<Entry> = entries
            .into_iter()
            .filter(|entry| entry.parent() == folder)
            .collect();
        held.sort_by_cached_key(|entry| (!entry.is_folder, entry.name().to_lowercase()));
        self.children.insert(folder.to_owned(), held);
        self.forget_removed();
    }

    /// Drops folders that a refresh no longer lists.
    fn forget_removed(&mut self) {
        loop {
            let folders: HashSet<&str> = self
                .children
                .values()
                .flatten()
                .filter(|entry| entry.is_folder)
                .map(|entry| entry.path.as_str())
                .collect();
            let gone: Vec<String> = self
                .children
                .keys()
                .filter(|path| !path.is_empty() && !folders.contains(path.as_str()))
                .cloned()
                .collect();
            if gone.is_empty() {
                return;
            }
            for path in gone {
                self.children.remove(&path);
                self.open.remove(&path);
            }
        }
    }

    /// The folders that are read, for a refresh.
    pub fn folders(&self) -> Vec<String> {
        self.children.keys().cloned().collect()
    }

    /// Folders worth opening all at once. One that Git ignores can hold tens of thousands.
    pub fn expandable(&self) -> Vec<String> {
        self.children
            .values()
            .flatten()
            .filter(|entry| entry.is_folder && !entry.ignored)
            .map(|entry| entry.path.clone())
            .collect()
    }

    pub fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        self.write("", 0, &mut rows);
        rows
    }

    fn write(&self, folder: &str, depth: usize, rows: &mut Vec<Row>) {
        for entry in self.children.get(folder).into_iter().flatten() {
            let mut entry = entry;
            let mut name = entry.name().to_owned();
            // A folder that holds only one folder is written with it.
            while entry.is_folder
                && let Some([only]) = self.children.get(&entry.path).map(Vec::as_slice)
                && only.is_folder
                && self.open.contains(&entry.path)
            {
                name = format!("{name}/{}", only.name());
                entry = only;
            }
            let open = entry.is_folder.then(|| self.open.contains(&entry.path));
            rows.push(Row {
                depth,
                name,
                entry: entry.clone(),
                open,
            });
            if open == Some(true) {
                self.write(&entry.path, depth + 1, rows);
            }
        }
    }
}

/// Search results as a tree that is open all the way, with the folders they are in.
pub fn search_rows(found: &[Entry], closed: &HashSet<String>) -> Vec<Row> {
    let mut all: HashMap<String, Entry> = HashMap::new();
    for entry in found {
        for (at, _) in entry.path.match_indices('/') {
            let path = &entry.path[..at];
            all.entry(path.to_owned()).or_insert_with(|| Entry {
                path: path.to_owned(),
                is_folder: true,
                ignored: false,
            });
        }
        all.insert(entry.path.clone(), entry.clone());
    }
    let mut tree = Tree::default();
    let folders: Vec<String> = all
        .values()
        .filter(|entry| entry.is_folder)
        .map(|entry| entry.path.clone())
        .collect();
    tree.open = folders
        .iter()
        .filter(|path| !closed.contains(*path))
        .cloned()
        .collect();
    for entry in all.into_values() {
        let parent = entry.parent().to_owned();
        tree.children.entry(parent).or_default().push(entry);
    }
    for held in tree.children.values_mut() {
        held.sort_by_cached_key(|entry| (!entry.is_folder, entry.name().to_lowercase()));
    }
    tree.rows()
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;

    fn entries(paths: &[&str]) -> Vec<Entry> {
        paths
            .iter()
            .map(|path| Entry {
                path: path.trim_end_matches('/').to_owned(),
                is_folder: path.ends_with('/'),
                ignored: path.starts_with("node_modules"),
            })
            .collect()
    }

    fn names(rows: &[Row]) -> Vec<(usize, &str)> {
        rows.iter()
            .map(|row| (row.depth, row.name.as_str()))
            .collect()
    }

    fn project() -> Tree {
        let mut tree = Tree::default();
        tree.read("", entries(&["b.md", "src/", "A.md", "node_modules/"]));
        tree
    }

    #[test]
    fn folders_come_first_and_open_when_read() {
        let mut tree = project();
        assert_eq!(
            names(&tree.rows()),
            [(0, "node_modules"), (0, "src"), (0, "A.md"), (0, "b.md")]
        );
        tree.open.insert("src".into());
        // An answer can hold deeper entries; they belong to folders of their own.
        tree.read("src", entries(&["src/ui/", "src/a.rs", "src/ui/deep.rs"]));
        assert_eq!(
            names(&tree.rows())[1..4],
            [(0, "src"), (1, "ui"), (1, "a.rs")]
        );
    }

    #[test]
    fn a_folder_that_was_removed_is_forgotten_with_all_in_it() {
        let mut tree = project();
        tree.open.extend(["src".to_owned(), "src/ui".to_owned()]);
        tree.read("src", entries(&["src/ui/"]));
        tree.read("src/ui", entries(&["src/ui/a.rs"]));
        assert_eq!(names(&tree.rows())[1..3], [(0, "src/ui"), (1, "a.rs")]);
        tree.read("", entries(&["b.md"]));
        assert_eq!(tree.folders(), [""]);
        assert!(tree.open.is_empty());
    }

    #[test]
    fn expand_all_leaves_ignored_folders_closed() {
        assert_eq!(project().expandable(), ["src"]);
    }

    #[test]
    fn search_shows_the_folders_around_a_match() {
        let found = entries(&["src/ui/a.rs", "src/ui/b.rs", "docs/a.md"]);
        assert_eq!(
            names(&search_rows(&found, &HashSet::new())),
            [
                (0, "docs"),
                (1, "a.md"),
                (0, "src/ui"),
                (1, "a.rs"),
                (1, "b.rs")
            ]
        );
        let closed = HashSet::from(["docs".to_owned()]);
        assert_eq!(search_rows(&found, &closed).len(), 4);
    }

    #[test]
    fn reads_an_answer() {
        let reply = json!({"entries": [{"path": "a", "kind": "directory", "ignored": true},
            {"path": "b", "kind": "file"}, {"kind": "file"}], "truncated": true});
        let (read, truncated) = read_entries(&reply).unwrap();
        assert_eq!(read.len(), 2);
        assert!(read[0].is_folder && read[0].ignored && !read[1].is_folder);
        assert!(truncated);
        assert_eq!(read_entries(&json!({})), None);
    }
}
