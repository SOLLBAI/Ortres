//! The changed files as folders (`apps/web/src/components/diffs/DiffFileTree.tsx`).

use std::collections::HashSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub depth: usize,
    /// A folder that holds only one folder is written with it, such as `src/views`.
    pub name: String,
    pub path: String,
    /// The place of the file in the diff; `None` for a folder.
    pub file: Option<usize>,
}

struct Node {
    name: String,
    path: String,
    file: Option<usize>,
    children: Vec<Node>,
}

/// The rows of `files`, which are places in the diff with their paths. A folder stands where its
/// first file is in the diff, so both read in the same order. `closed` names folders.
pub fn rows(files: &[(usize, &str)], closed: &HashSet<String>) -> Vec<Row> {
    let mut root: Vec<Node> = Vec::new();
    for (index, path) in files {
        let mut children = &mut root;
        let mut end = 0;
        for segment in path.split('/') {
            end += segment.len();
            let here = &path[..end];
            end += 1;
            let file = (here.len() == path.len()).then_some(*index);
            let held = children
                .iter()
                .position(|node| file.is_none() && node.file.is_none() && node.path == here);
            let at = held.unwrap_or_else(|| {
                children.push(Node {
                    name: segment.to_owned(),
                    path: here.to_owned(),
                    file,
                    children: Vec::new(),
                });
                children.len() - 1
            });
            children = &mut children[at].children;
        }
    }
    let mut rows = Vec::new();
    write(&root, 0, closed, &mut rows);
    rows
}

fn write(nodes: &[Node], depth: usize, closed: &HashSet<String>, rows: &mut Vec<Row>) {
    for node in nodes {
        let mut node = node;
        let mut name = node.name.clone();
        while let [only] = node.children.as_slice()
            && only.file.is_none()
        {
            name = format!("{name}/{}", only.name);
            node = only;
        }
        rows.push(Row {
            depth,
            name,
            path: node.path.clone(),
            file: node.file,
        });
        if !closed.contains(&node.path) {
            write(&node.children, depth + 1, closed, rows);
        }
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn shown(closed: &[&str]) -> Vec<(usize, String, Option<usize>)> {
        let files = [
            (0, "README.md"),
            (1, "apps/web/src/a.ts"),
            (2, "docs/x/y/z.md"),
            (4, "apps/web/src/ui/b.ts"),
        ];
        let closed = closed.iter().map(|path| (*path).to_owned()).collect();
        rows(&files, &closed)
            .into_iter()
            .map(|row| (row.depth, row.name, row.file))
            .collect()
    }

    #[test]
    fn follows_the_order_of_the_diff_and_joins_lonely_folders() {
        let row = |depth, name: &str, file| (depth, name.to_owned(), file);
        assert_eq!(
            shown(&[]),
            [
                row(0, "README.md", Some(0)),
                row(0, "apps/web/src", None),
                row(1, "a.ts", Some(1)),
                row(1, "ui", None),
                row(2, "b.ts", Some(4)),
                row(0, "docs/x/y", None),
                row(1, "z.md", Some(2)),
            ]
        );
    }

    #[test]
    fn a_closed_folder_hides_what_is_in_it() {
        assert_eq!(shown(&["apps/web/src", "docs/x/y"]).len(), 3);
    }
}
