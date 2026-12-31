//! File, thread and citation links in chat Markdown, from `apps/web/src/markdown-links.ts` and
//! `apps/web/src/components/chat/MarkdownFileLink.logic.ts`.

use ortres_shared::assistant_citations::{
    AssistantCitation, assistant_citation_label, parse_assistant_citation_href,
};
use ortres_shared::file_links::{parse_file_url_href, split_file_path_position};
use ortres_shared::markdown_file_links::resolve_markdown_file_link;
use ortres_shared::thread_links::{ThreadLink, parse_thread_link_href};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileLinkMeta {
    pub href: String,
    pub file_path: String,
    pub target_path: String,
    pub workspace_relative_path: Option<String>,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

impl FileLinkMeta {
    /// `filePath:line:column`, or the target path when it has no position.
    pub fn label(&self) -> String {
        match (self.line, self.column) {
            (Some(line), Some(column)) => format!("{}:{line}:{column}", self.file_path),
            (Some(line), None) => format!("{}:{line}", self.file_path),
            _ => self.file_path.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkdownLinkKind {
    File(FileLinkMeta),
    Thread(ThreadLink),
    Citation(AssistantCitation),
    External(String),
    Other(String),
}

impl MarkdownLinkKind {
    pub fn label(&self) -> String {
        match self {
            MarkdownLinkKind::File(meta) => meta.label(),
            MarkdownLinkKind::Thread(thread) => format!("Thread {}", thread.thread_id),
            MarkdownLinkKind::Citation(citation) => assistant_citation_label(citation),
            MarkdownLinkKind::External(href) | MarkdownLinkKind::Other(href) => href.clone(),
        }
    }

    pub fn href(&self) -> String {
        match self {
            MarkdownLinkKind::File(meta) => meta.href.clone(),
            MarkdownLinkKind::Thread(thread) => format!("t3-thread://v1/{}", thread.thread_id),
            MarkdownLinkKind::Citation(citation) => {
                ortres_shared::assistant_citations::format_assistant_citation_href(citation)
            }
            MarkdownLinkKind::External(href) | MarkdownLinkKind::Other(href) => href.clone(),
        }
    }
}

/// `resolveMarkdownFileLinkMeta`
pub fn resolve_file_link_meta(
    href: &str,
    cwd: Option<&str>,
    base_dir: Option<&str>,
    local_hostname: Option<&str>,
) -> Option<FileLinkMeta> {
    let workspace = base_dir.or(cwd);
    let (href, path) = if let Some(file_url) = parse_file_url_href(href, local_hostname) {
        let combined = format!("{}{}", file_url.path, file_url.hash);
        let position = resolve_markdown_file_link(&combined, workspace)
            .or_else(|| resolve_markdown_file_link(&file_url.path, workspace))?;
        (combined, position)
    } else {
        (
            href.to_owned(),
            resolve_markdown_file_link(href, workspace)?,
        )
    };
    let relative = cwd.and_then(|cwd| {
        let split = split_file_path_position(&path.path);
        let _ = split.path;
        ortres_paths::workspace_relative_file_path(&path.path, cwd)
    });
    Some(FileLinkMeta {
        href,
        file_path: path.path.clone(),
        target_path: path.path,
        workspace_relative_path: relative,
        line: path.line,
        column: path.column,
    })
}

/// Classifies a link in chat Markdown.
pub fn classify_markdown_link(
    href: &str,
    cwd: Option<&str>,
    base_dir: Option<&str>,
    local_hostname: Option<&str>,
) -> MarkdownLinkKind {
    if let Some(file) = resolve_file_link_meta(href, cwd, base_dir, local_hostname) {
        return MarkdownLinkKind::File(file);
    }
    if let Some(thread) = parse_thread_link_href(href) {
        return MarkdownLinkKind::Thread(thread);
    }
    if let Some(citation) = parse_assistant_citation_href(href) {
        return MarkdownLinkKind::Citation(citation);
    }
    if href.starts_with("http://") || href.starts_with("https://") || href.starts_with("mailto:") {
        return MarkdownLinkKind::External(href.to_owned());
    }
    MarkdownLinkKind::Other(href.to_owned())
}

/// `canUseMarkdownFileShellActions`
pub fn can_use_file_shell_actions(
    environment_id: Option<&str>,
    remote_open_mode: &str,
    is_remote_open_resolved: bool,
) -> bool {
    environment_id.is_some() && is_remote_open_resolved && remote_open_mode == "local-exec"
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FilePrimaryActions {
    pub can_open_in_editor: bool,
    pub can_open_in_browser: bool,
    pub can_open_in_panel: bool,
    pub can_open_media: bool,
}

/// `hasMarkdownFilePrimaryAction`
pub fn has_file_primary_action(actions: FilePrimaryActions) -> bool {
    actions.can_open_in_editor
        || actions.can_open_in_browser
        || actions.can_open_in_panel
        || actions.can_open_media
}

/// `shouldUseMarkdownFileBrowserPrimaryAction`
pub fn should_use_browser_primary_action(actions: FilePrimaryActions) -> bool {
    actions.can_open_in_browser && !actions.can_open_in_editor && !actions.can_open_in_panel
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileCopyMenuItem {
    pub id: &'static str,
    pub label: &'static str,
    pub value: String,
    pub title: &'static str,
}

/// `markdownFileCopyMenuItems`
pub fn file_copy_menu_items(
    target_path: &str,
    workspace_relative_path: Option<&str>,
) -> Vec<FileCopyMenuItem> {
    let mut items = vec![FileCopyMenuItem {
        id: "copy-full",
        label: "Copy full path",
        value: target_path.to_owned(),
        title: "Full path",
    }];
    if let Some(relative) = workspace_relative_path {
        let position = &target_path[split_file_path_position(target_path).path.len()..];
        items.insert(
            0,
            FileCopyMenuItem {
                id: "copy-relative",
                label: "Copy relative path",
                value: format!("{relative}{position}"),
                title: "Relative path",
            },
        );
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_file_links_with_positions() {
        let meta = resolve_file_link_meta("src/main.rs:12:4", Some("/repo"), None, None);
        assert_eq!(
            meta.as_ref().map(|meta| meta.label()),
            Some("src/main.rs:12:4".to_owned())
        );
        assert_eq!(
            meta.as_ref()
                .and_then(|meta| meta.workspace_relative_path.clone()),
            Some("src/main.rs".to_owned())
        );
        assert_eq!(
            resolve_file_link_meta("https://example.test/a.rs", Some("/repo"), None, None),
            None
        );
    }

    #[test]
    fn classifies_thread_and_citation_links() {
        assert!(matches!(
            classify_markdown_link("t3-thread://v1/thread-1", None, None, None),
            MarkdownLinkKind::Thread(ThreadLink { thread_id, .. }) if thread_id == "thread-1"
        ));
        let href =
            "t3-citation://v1?environmentId=env-1&threadId=thread-1&messageId=msg-1&text=Note";
        assert!(matches!(
            classify_markdown_link(href, None, None, None),
            MarkdownLinkKind::Citation(_)
        ));
        assert_eq!(
            classify_markdown_link("https://example.test/x", None, None, None),
            MarkdownLinkKind::External("https://example.test/x".to_owned())
        );
    }

    #[test]
    fn copies_paths_with_a_position_suffix() {
        let items = file_copy_menu_items("/repo/src/main.rs:12:4", Some("src/main.rs"));
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "copy-relative");
        assert_eq!(items[0].value, "src/main.rs:12:4");
        assert_eq!(items[1].value, "/repo/src/main.rs:12:4");
        assert_eq!(file_copy_menu_items("/repo/src/main.rs", None).len(), 1);
    }

    #[test]
    fn picks_the_browser_action_only_when_nothing_else_opens() {
        assert!(can_use_file_shell_actions(Some("env"), "local-exec", true));
        assert!(!can_use_file_shell_actions(Some("env"), "remote", true));
        assert!(!can_use_file_shell_actions(None, "local-exec", true));
        assert!(!can_use_file_shell_actions(
            Some("env"),
            "local-exec",
            false
        ));
        assert!(has_file_primary_action(FilePrimaryActions {
            can_open_media: true,
            ..Default::default()
        }));
        assert!(should_use_browser_primary_action(FilePrimaryActions {
            can_open_in_browser: true,
            ..Default::default()
        }));
        assert!(!should_use_browser_primary_action(FilePrimaryActions {
            can_open_in_editor: true,
            can_open_in_browser: true,
            ..Default::default()
        }));
    }
}
