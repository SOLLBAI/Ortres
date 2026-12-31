//! What the shell needs to stand a dialog over the thread page and act on what was picked.

use gpui_kit::*;

use super::{ActiveProjectTarget, FILESYSTEM_READ_SCOPE, SearchMode, SearchScreen};
use crate::screens::thread::page::{PanelTab, ThreadContext, ThreadEvent, ThreadPage, thread_of};
use crate::screens::thread::panel::shared::{folder, may};
use crate::shell::route::Route;
use crate::theme::Theme;

/// The dialog a keyboard command opens.
pub fn mode_of(command: &str) -> Option<SearchMode> {
    match command {
        "filePicker.toggle" => Some(SearchMode::Files),
        "projectSearch.toggle" => Some(SearchMode::Content),
        _ => None,
    }
}

/// The thread of the page at `path`, also a new one, when `main` is that page.
fn thread_at(main: Option<AnyView>, path: &str, cx: &App) -> Option<Entity<ThreadContext>> {
    let page = main?.downcast::<ThreadPage>().ok()?;
    let context = page.read(cx).context().clone();
    let shown = context.read(cx);
    let own = (shown.environment_id(), shown.thread_id());
    let (environment, thread) = thread_of(&Route::parse(path));
    (own == (environment.as_deref(), thread.as_deref())).then_some(context)
}

pub fn overlay(
    theme: Theme,
    mode: SearchMode,
    main: Option<AnyView>,
    path: &str,
    cx: &mut App,
) -> Entity<SearchScreen> {
    let target = thread_at(main, path, cx).and_then(|context| {
        let context = context.read(cx);
        let folder = folder(context, cx)?;
        Some(ActiveProjectTarget {
            // A new thread is in the active one.
            environment_id: context.environment_id().unwrap_or_default().to_owned(),
            cwd: folder.cwd,
            project_name: folder.project,
            filesystem_read: may(FILESYSTEM_READ_SCOPE, cx),
        })
    });
    cx.new(|cx| SearchScreen::live(theme, mode, target, cx))
}

/// Shows the picked file in the thread's right panel.
pub fn open_file(main: Option<AnyView>, at: &str, path: String, line: Option<u32>, cx: &mut App) {
    let tab = PanelTab::File { path, line };
    tell_thread(main, at, ThreadEvent::OpenPanel(tab), cx);
}

/// Tells the parts of the thread on screen.
pub fn tell_thread(main: Option<AnyView>, at: &str, event: ThreadEvent, cx: &mut App) {
    if let Some(context) = thread_at(main, at, cx) {
        context.update(cx, |_, cx| cx.emit(event));
    }
}
