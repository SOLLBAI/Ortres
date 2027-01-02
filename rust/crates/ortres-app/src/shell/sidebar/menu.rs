//! The menus of a thread, of several chosen threads and of a project folder
//! (`threadActionMenu.logic.ts`, `Sidebar.tsx`). What a menu offers is worked out here as plain
//! values; [`fill`] turns them into the popup.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::h_flex;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::*;

use super::snooze::Preset;
use super::strings;

/// What an entry does once it is picked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pick {
    Find,
    NewThreadOnBranch,
    Pin,
    Unpin,
    Settle,
    Unsettle,
    Snooze {
        until_ms: i64,
    },
    /// Asks for an own wake time.
    SnoozeCustom,
    Wake,
    Rename,
    OpenInNewWindow,
    SetGroup {
        id: String,
        name: String,
    },
    LeaveGroup,
    NewGroup,
    RenameGroup {
        id: String,
        name: String,
    },
    RemoveGroup {
        id: String,
    },
    RegenerateTitle,
    MarkUnread,
    FilterByProject,
    TurnIntoProject,
    MoveToProject {
        project_id: String,
    },
    AutoSettle(bool),
    CopyPath,
    CopyBranch,
    CopyThread,
    CopyThreadId,
    ProjectSettings,
    Archive,
    Delete,
    NewThread,
    PinProject(bool),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub label: String,
    pub detail: Option<String>,
    pub icon: Option<IconName>,
    pub pick: Option<Pick>,
    pub children: Vec<Self>,
    pub checked: Option<bool>,
    pub disabled: bool,
    pub destructive: bool,
    pub separator_before: bool,
}

impl Entry {
    fn new(label: impl Into<String>, icon: IconName, pick: Pick) -> Self {
        Self {
            label: label.into(),
            icon: Some(icon),
            pick: Some(pick),
            ..Self::default()
        }
    }

    fn parent(label: impl Into<String>, icon: IconName, children: Vec<Self>) -> Self {
        Self {
            label: label.into(),
            icon: Some(icon),
            children,
            ..Self::default()
        }
    }

    fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    fn after_separator(mut self) -> Self {
        self.separator_before = true;
        self
    }

    fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }
}

/// `ThreadActionMenuState`, the parts this app has.
#[derive(Clone, Debug, Default)]
pub struct ThreadMenu {
    pub can_operate: bool,
    /// The thread is the open one, so its page can search it.
    pub can_find: bool,
    /// Search results have no title field.
    pub can_rename: bool,
    pub branch: Option<String>,
    /// The project's name, and whether the list shows only that project.
    pub project: Option<(String, bool)>,
    pub config_loaded: bool,
    pub pinned: bool,
    pub settled: bool,
    pub snoozed: bool,
    pub can_snooze: bool,
    /// `None` when the server has no per-thread choice.
    pub auto_settle: Option<bool>,
    pub regenerating: bool,
    pub running: bool,
    pub has_completed_run: bool,
    pub can_turn_into_project: bool,
    /// Projects the thread can move to, as (id, title).
    pub move_targets: Vec<(String, String)>,
    pub presets: Vec<Preset>,
    pub group: Option<(String, String)>,
    pub groups: Vec<(String, String)>,
}

pub(super) fn snooze_entries(presets: &[Preset]) -> Vec<Entry> {
    let mut entries: Vec<Entry> = presets
        .iter()
        .map(|preset| Entry {
            label: preset.label.clone(),
            detail: (!preset.when.is_empty()).then(|| preset.when.clone()),
            pick: Some(Pick::Snooze {
                until_ms: preset.until_ms,
            }),
            ..Entry::default()
        })
        .collect();
    entries.push(Entry {
        label: strings::SNOOZE_CUSTOM.to_owned(),
        pick: Some(Pick::SnoozeCustom),
        separator_before: !presets.is_empty(),
        ..Entry::default()
    });
    entries
}

/// `buildThreadActionMenuItems`.
pub fn thread_entries(state: &ThreadMenu) -> Vec<Entry> {
    let denied = !state.can_operate;
    let mut entries = Vec::new();
    if state.can_find {
        entries.push(Entry::new(strings::FIND, IconName::TextSearch, Pick::Find));
    }
    if let Some(branch) = &state.branch {
        entries.push(Entry::new(
            strings::NEW_THREAD_ON.replace("{branch}", branch),
            IconName::MessageSquarePlus,
            Pick::NewThreadOnBranch,
        ));
    }
    // Pinning, settling and snoozing wait until the server has said what it supports.
    if state.config_loaded {
        let pin = if state.pinned {
            Entry::new(strings::UNPIN, IconName::PinOff, Pick::Unpin)
        } else {
            Entry::new(strings::PIN, IconName::Pin, Pick::Pin)
        };
        let settle = if state.settled {
            Entry::new(strings::UNSETTLE, IconName::CircleCheck, Pick::Unsettle)
        } else {
            Entry::new(strings::SETTLE, IconName::CircleCheck, Pick::Settle)
        };
        let snooze = if state.snoozed {
            Entry::new(strings::WAKE, IconName::Clock, Pick::Wake).disabled(denied)
        } else {
            let presets = snooze_entries(&state.presets);
            Entry::parent(strings::SNOOZE, IconName::Clock, presets)
                .disabled(denied || !state.can_snooze)
        };
        entries.extend([pin.disabled(denied), settle.disabled(denied), snooze]);
    }
    entries.push(
        Entry::new(strings::RENAME, IconName::Pencil, Pick::Rename)
            .disabled(denied || !state.can_rename)
            .after_separator(),
    );
    entries.push(
        Entry::new(
            strings::OPEN_IN_NEW_WINDOW,
            IconName::SquareArrowOutUpRight,
            Pick::OpenInNewWindow,
        )
        .disabled(denied),
    );
    if state.config_loaded {
        let label = if state.regenerating {
            strings::REGENERATING
        } else {
            strings::REGENERATE
        };
        entries.push(
            Entry::new(label, IconName::RefreshCw, Pick::RegenerateTitle)
                .disabled(denied || state.regenerating),
        );
    }
    if state.has_completed_run && !state.running {
        entries.push(Entry::new(
            strings::MARK_UNREAD,
            IconName::MailOpen,
            Pick::MarkUnread,
        ));
    }
    if let Some((project, only_this)) = &state.project {
        let label = if *only_this {
            strings::SHOW_ALL_PROJECTS.to_owned()
        } else {
            strings::FILTER_BY.replace("{project}", project)
        };
        entries.push(Entry::new(
            label,
            IconName::FolderTree,
            Pick::FilterByProject,
        ));
    }
    if state.can_turn_into_project {
        entries.push(
            Entry::new(
                strings::TURN_INTO_PROJECT,
                IconName::FolderPlus,
                Pick::TurnIntoProject,
            )
            .disabled(denied || state.running),
        );
    }
    if !state.move_targets.is_empty() {
        let choices = state
            .move_targets
            .iter()
            .map(|(project_id, title)| Entry {
                label: title.clone(),
                pick: Some(Pick::MoveToProject {
                    project_id: project_id.clone(),
                }),
                ..Entry::default()
            })
            .collect();
        entries.push(
            Entry::parent(strings::MOVE_TO_PROJECT, IconName::FolderTree, choices)
                .disabled(denied || state.running),
        );
    }
    if let Some(enabled) = state.auto_settle {
        let choice = |label: &str, value: bool| Entry {
            label: label.to_owned(),
            pick: Some(Pick::AutoSettle(value)),
            checked: Some(enabled == value),
            ..Entry::default()
        };
        entries.push(
            Entry::parent(
                strings::AUTO_SETTLE,
                IconName::Timer,
                vec![
                    choice(strings::FOLLOW_SETTINGS, true),
                    choice(strings::NEVER, false),
                ],
            )
            .disabled(denied),
        );
    }
    let mut group_choices: Vec<Entry> = state
        .groups
        .iter()
        .map(|(id, name)| Entry {
            label: name.clone(),
            pick: Some(Pick::SetGroup {
                id: id.clone(),
                name: name.clone(),
            }),
            checked: Some(
                state
                    .group
                    .as_ref()
                    .is_some_and(|(current, _)| current == id),
            ),
            ..Entry::default()
        })
        .collect();
    group_choices.push(
        Entry::new(strings::NEW_GROUP, IconName::FolderPlus, Pick::NewGroup).after_separator(),
    );
    if let Some((id, name)) = &state.group {
        group_choices.push(Entry::new(
            strings::LEAVE_GROUP,
            IconName::Folder,
            Pick::LeaveGroup,
        ));
        group_choices.push(Entry::new(
            strings::RENAME_GROUP,
            IconName::Pencil,
            Pick::RenameGroup {
                id: id.clone(),
                name: name.clone(),
            },
        ));
        group_choices.push(
            Entry::new(
                strings::REMOVE_GROUP,
                IconName::Trash,
                Pick::RemoveGroup { id: id.clone() },
            )
            .destructive(),
        );
    }
    entries.push(
        Entry::parent(strings::GROUP, IconName::Folder, group_choices)
            .disabled(denied)
            .after_separator(),
    );
    let mut copies = vec![Entry::new(
        strings::COPY_PATH,
        IconName::Folder,
        Pick::CopyPath,
    )];
    if state.branch.is_some() {
        copies.push(Entry::new(
            strings::COPY_BRANCH,
            IconName::GitBranch,
            Pick::CopyBranch,
        ));
    }
    copies.push(Entry::new(
        strings::COPY_THREAD,
        IconName::MessageSquare,
        Pick::CopyThread,
    ));
    copies.push(Entry::new(
        strings::COPY_THREAD_ID,
        IconName::Hash,
        Pick::CopyThreadId,
    ));
    entries.push(Entry::parent(strings::COPY, IconName::Copy, copies).after_separator());
    if state.project.is_some() {
        entries.push(Entry::new(
            strings::PROJECT_SETTINGS,
            IconName::Settings,
            Pick::ProjectSettings,
        ));
    }
    entries.push(
        Entry::new(strings::ARCHIVE, IconName::Archive, Pick::Archive)
            .disabled(denied || state.running)
            .after_separator(),
    );
    entries.push(
        Entry::new(strings::DELETE, IconName::Trash, Pick::Delete)
            .disabled(denied)
            .destructive(),
    );
    entries
}

/// Several chosen threads.
#[derive(Clone, Debug, Default)]
pub struct BulkMenu {
    pub can_operate: bool,
    pub config_loaded: bool,
    pub count: usize,
    pub pinned: usize,
    pub unsettled: usize,
    pub can_snooze: bool,
    pub regeneratable: usize,
    pub presets: Vec<Preset>,
}

pub fn bulk_entries(state: &BulkMenu) -> Vec<Entry> {
    let denied = !state.can_operate;
    let counted = |label: &str, count: usize| label.replace("{count}", &count.to_string());
    let mut entries = Vec::new();
    if state.config_loaded && state.pinned > 0 {
        entries.push(
            Entry::new(
                counted(strings::BULK_UNPIN, state.pinned),
                IconName::PinOff,
                Pick::Unpin,
            )
            .disabled(denied),
        );
    }
    entries.push(
        Entry::new(
            counted(strings::BULK_SETTLE, state.count),
            IconName::CircleCheck,
            Pick::Settle,
        )
        .disabled(denied || state.unsettled == 0),
    );
    if state.can_snooze {
        entries.push(
            Entry::parent(
                counted(strings::BULK_SNOOZE, state.count),
                IconName::Clock,
                snooze_entries(&state.presets),
            )
            .disabled(denied),
        );
    }
    if state.config_loaded {
        let label = if state.regeneratable == 1 {
            strings::BULK_REGENERATE_ONE.to_owned()
        } else {
            counted(strings::BULK_REGENERATE, state.regeneratable)
        };
        entries.push(
            Entry::new(label, IconName::RefreshCw, Pick::RegenerateTitle)
                .disabled(denied || state.regeneratable == 0),
        );
    }
    entries.push(Entry::new(
        counted(strings::BULK_MARK_UNREAD, state.count),
        IconName::MailOpen,
        Pick::MarkUnread,
    ));
    entries.push(
        Entry::new(
            counted(strings::BULK_DELETE, state.count),
            IconName::Trash,
            Pick::Delete,
        )
        .disabled(denied)
        .destructive(),
    );
    entries
}

/// A project folder; `pinned` is `None` when it cannot be pinned.
pub fn project_entries(pinned: Option<bool>, has_settings: bool) -> Vec<Entry> {
    let mut entries = vec![
        Entry::new(strings::NEW_THREAD, IconName::SquarePen, Pick::NewThread),
        Entry::new(strings::COPY_PROJECT_PATH, IconName::Copy, Pick::CopyPath),
    ];
    if let Some(pinned) = pinned {
        entries.push(if pinned {
            Entry::new(
                strings::UNPIN_PROJECT,
                IconName::PinOff,
                Pick::PinProject(false),
            )
        } else {
            Entry::new(strings::PIN_PROJECT, IconName::Pin, Pick::PinProject(true))
        });
    }
    if has_settings {
        entries.push(Entry::new(
            strings::PROJECT_SETTINGS,
            IconName::Settings,
            Pick::ProjectSettings,
        ));
    }
    entries
}

pub type OnPick = Rc<dyn Fn(Pick, &mut Window, &mut App)>;

/// Puts `entries` in the popup.
pub fn fill(
    mut menu: PopupMenu,
    entries: &[Entry],
    on_pick: &OnPick,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    for entry in entries {
        if entry.separator_before {
            menu = menu.separator();
        }
        if !entry.children.is_empty() && !entry.disabled {
            let (children, on_pick) = (entry.children.clone(), on_pick.clone());
            menu = menu.submenu_with_icon(
                entry.icon.map(Into::into),
                entry.label.clone(),
                window,
                cx,
                move |menu, window, cx| fill(menu, &children, &on_pick, window, cx),
            );
            continue;
        }
        let mut item = match &entry.detail {
            None => PopupMenuItem::new(entry.label.clone()),
            Some(detail) => {
                let (label, detail) = (entry.label.clone(), detail.clone());
                let name = format!("{label}, {detail}");
                PopupMenuItem::element(move |_, cx| {
                    h_flex()
                        .w_full()
                        .gap_4()
                        .justify_between()
                        .child(label.clone())
                        .child(
                            div()
                                .text_color(cx.theme().muted_foreground)
                                .child(detail.clone()),
                        )
                })
                .accessibility_label(name)
            }
        };
        if let Some(icon) = entry.icon {
            item = item.icon(icon);
        }
        if let Some(checked) = entry.checked {
            item = item.checked(checked);
        }
        if entry.destructive {
            item = item.danger();
        }
        if let Some(pick) = entry.pick.clone() {
            let on_pick = on_pick.clone();
            item = item.on_click(move |_, window, cx| on_pick(pick.clone(), window, cx));
        }
        menu = menu.item(item.disabled(entry.disabled));
    }
    menu
}
