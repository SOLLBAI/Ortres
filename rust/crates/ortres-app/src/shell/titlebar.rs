//! In-window title bar menus, copied from `apps/web/src/components/AppMenubar.tsx`
//! (F5, #4147). The top bar is 40px high; what the items do is handled by the
//! shell, which maps each action to a route, a command, or a window action.

use gpui_kit::Action;
use gpui_kit::component::input;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuId {
    File,
    Edit,
    View,
    Terminal,
    Help,
}

impl MenuId {
    pub const ALL: [MenuId; 5] = [
        MenuId::File,
        MenuId::Edit,
        MenuId::View,
        MenuId::Terminal,
        MenuId::Help,
    ];

    pub fn label(self) -> &'static str {
        match self {
            MenuId::File => "File",
            MenuId::Edit => "Edit",
            MenuId::View => "View",
            MenuId::Terminal => "Terminal",
            MenuId::Help => "Help",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditAction {
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
}

impl EditAction {
    /// What the field with the focus listens to.
    pub fn action(self) -> Box<dyn Action> {
        match self {
            EditAction::Undo => Box::new(input::Undo),
            EditAction::Redo => Box::new(input::Redo),
            EditAction::Cut => Box::new(input::Cut),
            EditAction::Copy => Box::new(input::Copy),
            EditAction::Paste => Box::new(input::Paste),
            EditAction::SelectAll => Box::new(input::SelectAll),
        }
    }

    /// The web `document.execCommand` name.
    pub fn command(self) -> &'static str {
        match self {
            EditAction::Undo => "undo",
            EditAction::Redo => "redo",
            EditAction::Cut => "cut",
            EditAction::Copy => "copy",
            EditAction::Paste => "paste",
            EditAction::SelectAll => "selectAll",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuAction {
    NavigatePath(&'static str),
    NavigateScreen(&'static str),
    OpenOverlay(&'static str),
    Command(&'static str),
    Edit(EditAction),
    Reload,
    ZoomIn,
    ZoomOut,
    ActualSize,
    CloseWindow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TitleMenuItem {
    pub label: &'static str,
    pub action: MenuAction,
    /// Command name whose default chord is shown, or `None`.
    pub command: Option<&'static str>,
    /// Chord shown directly when the menu item does not have a web command.
    pub chord: Option<&'static str>,
    pub requires_thread: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuRow {
    Item(TitleMenuItem),
    Separator,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuSpec {
    pub id: MenuId,
    pub rows: &'static [MenuRow],
}

const fn item(label: &'static str, action: MenuAction) -> MenuRow {
    MenuRow::Item(TitleMenuItem {
        label,
        action,
        command: None,
        chord: None,
        requires_thread: false,
    })
}

const fn command_item(label: &'static str, action: MenuAction, command: &'static str) -> MenuRow {
    MenuRow::Item(TitleMenuItem {
        label,
        action,
        command: Some(command),
        chord: None,
        requires_thread: false,
    })
}

const fn chord_item(label: &'static str, action: MenuAction, chord: &'static str) -> MenuRow {
    MenuRow::Item(TitleMenuItem {
        label,
        action,
        command: None,
        chord: Some(chord),
        requires_thread: false,
    })
}

const fn terminal_item(label: &'static str, action: MenuAction) -> MenuRow {
    MenuRow::Item(TitleMenuItem {
        label,
        action,
        command: None,
        chord: None,
        requires_thread: true,
    })
}

const FILE_ROWS: &[MenuRow] = &[
    item("New Thread", MenuAction::NavigatePath("/new")),
    item("Add Project…", MenuAction::NavigateScreen("U7")),
    MenuRow::Separator,
    chord_item("Settings…", MenuAction::NavigateScreen("F8"), "mod+,"),
    MenuRow::Separator,
    item("Close Window", MenuAction::CloseWindow),
];

const EDIT_ROWS: &[MenuRow] = &[
    chord_item("Undo", MenuAction::Edit(EditAction::Undo), "mod+z"),
    chord_item("Redo", MenuAction::Edit(EditAction::Redo), "mod+shift+z"),
    MenuRow::Separator,
    chord_item("Cut", MenuAction::Edit(EditAction::Cut), "mod+x"),
    chord_item("Copy", MenuAction::Edit(EditAction::Copy), "mod+c"),
    chord_item("Paste", MenuAction::Edit(EditAction::Paste), "mod+v"),
    chord_item(
        "Select All",
        MenuAction::Edit(EditAction::SelectAll),
        "mod+a",
    ),
];

const VIEW_ROWS: &[MenuRow] = &[
    command_item(
        "Toggle Sidebar",
        MenuAction::Command("sidebar.toggle"),
        "sidebar.toggle",
    ),
    command_item(
        "Command Palette…",
        MenuAction::OpenOverlay("U5"),
        "commandPalette.toggle",
    ),
    MenuRow::Separator,
    chord_item("Reload", MenuAction::Reload, "mod+r"),
    MenuRow::Separator,
    chord_item("Zoom In", MenuAction::ZoomIn, "mod+="),
    chord_item("Zoom Out", MenuAction::ZoomOut, "mod+-"),
    chord_item("Actual Size", MenuAction::ActualSize, "mod+0"),
];

const TERMINAL_ROWS: &[MenuRow] = &[
    MenuRow::Item(TitleMenuItem {
        label: "New Terminal",
        action: MenuAction::Command("terminal.new"),
        command: Some("terminal.new"),
        chord: None,
        requires_thread: true,
    }),
    MenuRow::Item(TitleMenuItem {
        label: "Toggle Terminal",
        action: MenuAction::Command("terminal.toggle"),
        command: Some("terminal.toggle"),
        chord: None,
        requires_thread: true,
    }),
    MenuRow::Separator,
    terminal_item("Split Terminal", MenuAction::Command("terminal.split")),
    terminal_item(
        "Split Terminal Vertically",
        MenuAction::Command("terminal.splitVertical"),
    ),
];

const HELP_ROWS: &[MenuRow] = &[
    command_item(
        "Command Palette",
        MenuAction::OpenOverlay("U5"),
        "commandPalette.toggle",
    ),
    item("Keyboard Shortcuts", MenuAction::NavigatePath("/settings")),
];

const FILE_MENU: MenuSpec = MenuSpec {
    id: MenuId::File,
    rows: FILE_ROWS,
};
const EDIT_MENU: MenuSpec = MenuSpec {
    id: MenuId::Edit,
    rows: EDIT_ROWS,
};
const VIEW_MENU: MenuSpec = MenuSpec {
    id: MenuId::View,
    rows: VIEW_ROWS,
};
const TERMINAL_MENU: MenuSpec = MenuSpec {
    id: MenuId::Terminal,
    rows: TERMINAL_ROWS,
};
const HELP_MENU: MenuSpec = MenuSpec {
    id: MenuId::Help,
    rows: HELP_ROWS,
};

pub const MENUS: &[MenuSpec] = &[FILE_MENU, EDIT_MENU, VIEW_MENU, TERMINAL_MENU, HELP_MENU];

pub fn menu(id: MenuId) -> &'static MenuSpec {
    match id {
        MenuId::File => &FILE_MENU,
        MenuId::Edit => &EDIT_MENU,
        MenuId::View => &VIEW_MENU,
        MenuId::Terminal => &TERMINAL_MENU,
        MenuId::Help => &HELP_MENU,
    }
}

/// Zoom limits from `AppMenubar.tsx`.
pub const ZOOM_MIN: f32 = 0.5;
pub const ZOOM_MAX: f32 = 2.0;
pub const ZOOM_STEP: f32 = 0.1;

pub fn apply_zoom(current: f32, delta: f32) -> f32 {
    ((current + delta).clamp(ZOOM_MIN, ZOOM_MAX) * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(id: MenuId) -> Vec<Option<&'static str>> {
        menu(id)
            .rows
            .iter()
            .map(|row| match row {
                MenuRow::Item(item) => Some(item.label),
                MenuRow::Separator => None,
            })
            .collect()
    }

    #[test]
    fn menus_match_app_menubar_order_and_words() {
        assert_eq!(MenuId::ALL.len(), 5);
        assert_eq!(
            labels(MenuId::File),
            vec![
                Some("New Thread"),
                Some("Add Project…"),
                None,
                Some("Settings…"),
                None,
                Some("Close Window"),
            ]
        );
        assert_eq!(
            labels(MenuId::Edit),
            vec![
                Some("Undo"),
                Some("Redo"),
                None,
                Some("Cut"),
                Some("Copy"),
                Some("Paste"),
                Some("Select All"),
            ]
        );
        assert_eq!(
            labels(MenuId::View),
            vec![
                Some("Toggle Sidebar"),
                Some("Command Palette…"),
                None,
                Some("Reload"),
                None,
                Some("Zoom In"),
                Some("Zoom Out"),
                Some("Actual Size"),
            ]
        );
        assert_eq!(
            labels(MenuId::Terminal),
            vec![
                Some("New Terminal"),
                Some("Toggle Terminal"),
                None,
                Some("Split Terminal"),
                Some("Split Terminal Vertically"),
            ]
        );
        assert_eq!(
            labels(MenuId::Help),
            vec![Some("Command Palette"), Some("Keyboard Shortcuts"),]
        );
    }

    #[test]
    fn every_terminal_item_needs_a_chat() {
        let terminal_items: Vec<TitleMenuItem> = menu(MenuId::Terminal)
            .rows
            .iter()
            .filter_map(|row| match row {
                MenuRow::Item(item) => Some(*item),
                MenuRow::Separator => None,
            })
            .collect();
        assert!(terminal_items.iter().all(|item| item.requires_thread));
    }

    #[test]
    fn settings_and_palette_commands_are_wired() {
        let file_items: Vec<TitleMenuItem> = menu(MenuId::File)
            .rows
            .iter()
            .filter_map(|row| match row {
                MenuRow::Item(item) => Some(*item),
                MenuRow::Separator => None,
            })
            .collect();
        assert_eq!(file_items[1].action, MenuAction::NavigateScreen("U7"));
        assert_eq!(file_items[2].action, MenuAction::NavigateScreen("F8"));
        assert_eq!(file_items[2].chord, Some("mod+,"));
        assert_eq!(
            menu(MenuId::View).rows[1],
            MenuRow::Item(TitleMenuItem {
                label: "Command Palette…",
                action: MenuAction::OpenOverlay("U5"),
                command: Some("commandPalette.toggle"),
                chord: None,
                requires_thread: false,
            })
        );
    }

    #[test]
    fn zoom_clamps_and_rounds_like_the_web_menu() {
        assert_eq!(apply_zoom(1.0, ZOOM_STEP), 1.1);
        assert_eq!(apply_zoom(2.0, ZOOM_STEP), 2.0);
        assert_eq!(apply_zoom(0.5, -ZOOM_STEP), 0.5);
        assert_eq!(apply_zoom(0.55, ZOOM_STEP), 0.7);
    }
}
