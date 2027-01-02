//! Thread windows popped out of the main window, with their addresses kept across restarts.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gpui_kit::*;
use ortres_shared::atomic_write::write_file_string_atomically;

use crate::live::Live;
use crate::shell::route::{Route, ThreadRouteTarget};

pub const FILE: &str = "popped-threads.json";

struct File(PathBuf);

impl Global for File {}

#[derive(Default)]
struct Popped {
    /// Addresses of the open popped-out windows, in the order they opened.
    routes: Vec<String>,
    windows: HashMap<WindowId, String>,
    restored: bool,
}

impl Global for Popped {}

/// Keeps the window list at `path` instead of beside the preferences; for tests.
pub fn keep_in(path: PathBuf, cx: &mut App) {
    cx.set_global(File(path));
}

fn file_path(cx: &App) -> Option<PathBuf> {
    cx.try_global::<File>()
        .map(|file| file.0.clone())
        .or_else(|| Live::get(cx)?.preferences().beside(FILE))
}

/// The persisted thread window addresses, ignoring anything unreadable.
pub fn read_routes(path: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let list: Vec<String> = serde_json::from_str(&text).unwrap_or_default();
    let mut routes = Vec::new();
    for route in list {
        if matches!(
            Route::parse(&route).thread_target(),
            Some(ThreadRouteTarget::Server { .. })
        ) && !routes.contains(&route)
        {
            routes.push(route);
        }
    }
    routes
}

pub fn write_routes(path: &Path, routes: &[String]) {
    let _ = write_file_string_atomically(path, &serde_json::json!(routes).to_string());
}

fn persist(cx: &mut App) {
    if let Some(path) = file_path(cx) {
        write_routes(&path, &cx.default_global::<Popped>().routes);
    }
}

/// Opens `route` in its own window, or brings its window forward when already open.
pub fn open(route: String, cx: &mut App) {
    if !matches!(
        Route::parse(&route).thread_target(),
        Some(ThreadRouteTarget::Server { .. })
    ) {
        return;
    }
    {
        let windows = cx.windows();
        let state = cx.default_global::<Popped>();
        if let Some(id) = state
            .windows
            .iter()
            .find_map(|(id, held)| (held == &route).then_some(*id))
            && let Some(handle) = windows.into_iter().find(|w| w.window_id() == id)
        {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            return;
        }
        if !state.routes.contains(&route) {
            state.routes.push(route.clone());
            persist(cx);
        }
    }
    spawn_open(route, cx);
}

fn spawn_open(route: String, cx: &mut App) {
    let opening = crate::shell::open_shell_window_at(cx, &route);
    cx.spawn(async move |cx| {
        let opened = opening.await;
        cx.update(|cx| match opened {
            Ok((window, _)) => {
                let state = cx.default_global::<Popped>();
                state.windows.insert(window.window_id(), route.clone());
                if !state.routes.contains(&route) {
                    state.routes.push(route.clone());
                }
                persist(cx);
            }
            Err(error) => {
                eprintln!("Could not open the thread window: {error:#}");
                let state = cx.default_global::<Popped>();
                state.routes.retain(|held| held != &route);
                persist(cx);
            }
        });
    })
    .detach();
}

/// Reopens the thread windows that were open when the app last ran.
pub fn restore(cx: &mut App) {
    if std::mem::replace(&mut cx.default_global::<Popped>().restored, true) {
        return;
    }
    let Some(path) = file_path(cx) else {
        return;
    };
    let routes = read_routes(&path);
    cx.default_global::<Popped>().routes = routes.clone();
    for route in routes {
        spawn_open(route, cx);
    }
}

/// Remembers a window closing: a thread window leaves the saved list and its thread keeps running.
pub fn closed(window: WindowId, cx: &mut App) {
    let state = cx.default_global::<Popped>();
    let Some(route) = state.windows.remove(&window) else {
        return;
    };
    state.routes.retain(|held| held != &route);
    persist(cx);
}

/// The addresses of the thread windows open now.
pub fn open_routes(cx: &App) -> Vec<String> {
    cx.try_global::<Popped>()
        .map(|state| state.routes.clone())
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "popout_tests.rs"]
mod tests;
