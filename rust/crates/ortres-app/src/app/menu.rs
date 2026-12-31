//! The menu bar that macOS draws for the app in front, and the keys that only it brings:
//! `DesktopApplicationMenu.ts`. Elsewhere the menus are in the window.

use gpui_kit::component::input;
use gpui_kit::*;

use crate::shell::{self, titlebar::MenuAction};

actions!(
    app_menu,
    [
        About,
        OpenSettings,
        Hide,
        HideOthers,
        ShowAll,
        Quit,
        CloseWindow,
        Reload,
        ActualSize,
        ZoomIn,
        ZoomOut,
        ToggleFullScreen,
        Minimize,
        Zoom,
    ]
);

/// Call once the app runs, before its first window.
pub fn start(cx: &mut App) {
    if !cfg!(target_os = "macos") {
        return;
    }
    cx.on_action(|_: &About, cx| super::window::open_at("/settings/about".to_owned(), cx));
    cx.on_action(|_: &OpenSettings, cx| super::window::open_at("/settings/general".to_owned(), cx));
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &CloseWindow, cx| shell::perform(MenuAction::CloseWindow, cx));
    cx.on_action(|_: &Reload, cx| shell::perform(MenuAction::Reload, cx));
    cx.on_action(|_: &ActualSize, cx| shell::perform(MenuAction::ActualSize, cx));
    cx.on_action(|_: &ZoomIn, cx| shell::perform(MenuAction::ZoomIn, cx));
    cx.on_action(|_: &ZoomOut, cx| shell::perform(MenuAction::ZoomOut, cx));
    cx.on_action(|_: &ToggleFullScreen, cx| in_window(cx, |window| window.toggle_fullscreen()));
    cx.on_action(|_: &Minimize, cx| in_window(cx, |window| window.minimize_window()));
    cx.on_action(|_: &Zoom, cx| in_window(cx, |window| window.zoom_window()));
    // The keys of the other entries belong to the page, which may want them for itself.
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, None),
    ]);
    cx.set_menus(menus());
}

fn in_window(cx: &mut App, run: impl FnOnce(&mut Window) + 'static) {
    cx.defer(move |cx| {
        if let Some(window) = shell::window(cx) {
            let _ = window.update(cx, |_, window, _| run(window));
        }
    });
}

fn menus() -> Vec<Menu> {
    let line = MenuItem::separator;
    let menu = |name: &'static str, items: Vec<MenuItem>| Menu {
        name: name.into(),
        items,
        disabled: false,
    };
    vec![
        menu(
            "Ortres",
            vec![
                MenuItem::action("About Ortres", About),
                line(),
                MenuItem::action("Settings...", OpenSettings),
                line(),
                MenuItem::os_submenu("Services", SystemMenuType::Services),
                line(),
                MenuItem::action("Hide Ortres", Hide),
                MenuItem::action("Hide Others", HideOthers),
                MenuItem::action("Show All", ShowAll),
                line(),
                MenuItem::action("Quit Ortres", Quit),
            ],
        ),
        menu("File", vec![MenuItem::action("Close Window", CloseWindow)]),
        menu(
            "Edit",
            vec![
                MenuItem::os_action("Undo", input::Undo, OsAction::Undo),
                MenuItem::os_action("Redo", input::Redo, OsAction::Redo),
                line(),
                MenuItem::os_action("Cut", input::Cut, OsAction::Cut),
                MenuItem::os_action("Copy", input::Copy, OsAction::Copy),
                MenuItem::os_action("Paste", input::Paste, OsAction::Paste),
                line(),
                MenuItem::os_action("Select All", input::SelectAll, OsAction::SelectAll),
            ],
        ),
        menu(
            "View",
            vec![
                MenuItem::action("Reload", Reload),
                line(),
                MenuItem::action("Actual Size", ActualSize),
                MenuItem::action("Zoom In", ZoomIn),
                MenuItem::action("Zoom Out", ZoomOut),
                line(),
                MenuItem::action("Toggle Full Screen", ToggleFullScreen),
            ],
        ),
        menu(
            "Window",
            vec![
                MenuItem::action("Minimize", Minimize),
                MenuItem::action("Zoom", Zoom),
            ],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{TestAppContext, px};

    use crate::open_app_window;
    use crate::screens::add_project::{self, Start};
    use crate::shell::{self, titlebar::EditAction, titlebar::MenuAction};

    #[gpui_kit::test]
    fn the_edit_entries_reach_the_field_with_the_focus(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let _opening = cx.update(open_app_window);
        cx.run_until_parked();
        cx.update(|cx| add_project::request(Start::Folder, cx));
        cx.run_until_parked();
        for edit in [EditAction::SelectAll, EditAction::Copy] {
            cx.update(|cx| shell::perform(MenuAction::Edit(edit), cx));
            cx.run_until_parked();
        }
        let copied = cx.update(|cx| cx.read_from_clipboard());
        assert_eq!(copied.and_then(|it| it.text()).as_deref(), Some("~/"));
    }

    #[gpui_kit::test]
    fn an_open_menu_lies_over_the_page_and_zooms_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let _opening = cx.update(open_app_window);
        cx.run_until_parked();
        let window = cx.update(|cx| shell::window(cx)).expect("a window");
        for id in ["menubar-View", "menu-View-row-5"] {
            let focused = window.update(cx, |_, window, cx| {
                window.render_frame(cx);
                let before = window.focused(cx);
                window.click(id, cx);
                (before, window.focused(cx))
            });
            let (before, after) = focused.expect("the window is open");
            assert!(before.is_some() && before == after, "Edit needs the field");
            cx.run_until_parked();
        }
        let em = window.update(cx, |_, window, cx| {
            window.render_frame(cx);
            window.rem_size()
        });
        assert_eq!(em.expect("the window is open"), px(16. * 1.1));
    }
}
