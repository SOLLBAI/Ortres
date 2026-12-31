//! File, thread and citation links in chat Markdown, from `apps/web/src/markdown-links.ts` and
//! `apps/web/src/components/chat/MarkdownFileLink.logic.ts`.

use std::collections::HashMap;

use ortres_shared::assistant_citations::{
    AssistantCitation, assistant_citation_label, parse_assistant_citation_href,
};
use ortres_shared::file_links::{
    FilePathPosition, file_link_label, parse_file_url_href, split_file_path_position,
};
use ortres_shared::markdown_file_links::markdown_file_link_position;
use ortres_shared::thread_links::{ThreadLink, parse_thread_link_href};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileLinkMeta {
    pub href: String,
    pub position: FilePathPosition,
    pub workspace_relative_path: Option<String>,
}

impl FileLinkMeta {
    /// The file's name and position, such as `main.rs · L12:C4`.
    pub fn label(&self) -> String {
        file_link_label(&self.position, &HashMap::new())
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
    /// What the link shows, given the text its author wrote.
    pub fn label(&self, written: &str) -> String {
        match self {
            Self::File(meta) => meta.label(),
            // An autolink's text is its own URL, which is no label.
            Self::Thread(_) if written.is_empty() || parse_thread_link_href(written).is_some() => {
                "Thread".to_owned()
            }
            Self::Citation(citation) => assistant_citation_label(citation),
            Self::Thread(_) | Self::External(_) | Self::Other(_) => written.to_owned(),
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
    let position = match parse_file_url_href(href, local_hostname) {
        Some(file_url) => {
            markdown_file_link_position(&format!("{}{}", file_url.path, file_url.hash), workspace)
        }
        None => markdown_file_link_position(href, workspace),
    }?;
    let workspace_relative_path = ortres_paths::workspace_relative_file_path(&position.path, cwd);
    Some(FileLinkMeta {
        href: href.to_owned(),
        position,
        workspace_relative_path,
    })
}

/// Classifies a link in chat Markdown.
pub fn classify_markdown_link(
    href: &str,
    cwd: Option<&str>,
    base_dir: Option<&str>,
    local_hostname: Option<&str>,
) -> MarkdownLinkKind {
    if let Some(citation) = parse_assistant_citation_href(href) {
        return MarkdownLinkKind::Citation(citation);
    }
    if let Some(thread) = parse_thread_link_href(href) {
        return MarkdownLinkKind::Thread(thread);
    }
    if let Some(file) = resolve_file_link_meta(href, cwd, base_dir, local_hostname) {
        return MarkdownLinkKind::File(file);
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
        let position = &target_path[split_file_path_position(target_path, "").path.len()..];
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
            Some("main.rs · L12:C4".to_owned())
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
        assert_eq!(
            classify_markdown_link("t3-thread://v1/thread-1", None, None, None)
                .label("t3-thread://v1/thread-1"),
            "Thread"
        );
        let href = "t3-citation://v1/env-1/thread-1/msg-1?text=Note&start=0&end=4&prefix=&suffix=";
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
