//! What the tabs of the right panel share: the thread's folder, what the server allows, and the
//! controls that look the same in each of them.

use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _};
use gpui_kit::*;
use ortres_client::connection::{ConnectionStatus, RpcError};
use serde_json::Value;

use crate::data::{DataError, PermissionStatus};
use crate::live::Live;
use crate::screens::thread::git::place::Place;
use crate::screens::thread::page::ThreadContext;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton, Spinner, SpinnerSize, SpinnerTone};

/// Where the files of a thread are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub cwd: String,
    pub project: String,
}

/// The thread's own checkout, or the folder of its project.
pub fn folder(context: &ThreadContext, cx: &App) -> Option<Folder> {
    let shell = Live::get(cx)?.shell()?;
    let snapshot = shell.snapshot.as_ref()?;
    let Some(thread_id) = context.thread_id() else {
        // A new thread works in the project and worktree that the branch bar holds.
        let place = Place::read(context, cx);
        let project = place.project.as_ref()?;
        return Some(Folder {
            cwd: place.cwd()?.to_owned(),
            project: project.str("title").unwrap_or_default().to_owned(),
        });
    };
    let thread = snapshot.threads.iter().find(|row| row.id() == thread_id)?;
    let project_id = thread.str("projectId")?;
    let project = snapshot
        .projects
        .iter()
        .find(|row| row.id() == project_id)?;
    let cwd = thread
        .str("worktreePath")
        .or_else(|| project.str("workspaceRoot"))?;
    Some(Folder {
        cwd: cwd.to_owned(),
        project: project.str("title").unwrap_or_default().to_owned(),
    })
}

pub fn is_connected(cx: &App) -> bool {
    Live::get(cx).and_then(Live::connection) == Some(ConnectionStatus::Connected)
}

pub const READ_FILES: &str = "filesystem:read";
pub const WRITE_FILES: &str = "filesystem:write";

/// False only when this connection is known to lack `scope`; the server checks it in any case.
pub fn may(scope: &str, cx: &App) -> bool {
    let environment = Live::get(cx)
        .and_then(Live::data)
        .and_then(|data| data.environment(None).ok());
    match environment.map(|environment| environment.permission_status()) {
        Some(PermissionStatus::Granted(scopes)) => scopes.iter().any(|held| held == scope),
        _ => true,
    }
}

/// The server's own words when it sent some.
pub fn failure(error: &DataError) -> String {
    if let DataError::Rpc {
        error: RpcError::Fail(value),
        ..
    } = error
        && let Some(message) = value.get("message").and_then(Value::as_str)
    {
        return message.to_owned();
    }
    error.to_string()
}

/// A preference that is on or off, under the web app's name.
pub fn preference(key: &str, default: bool, cx: &App) -> bool {
    Live::get(cx)
        .and_then(|live| live.preferences().values().get(key)?.as_bool())
        .unwrap_or(default)
}

/// `path` as the server reads it, inside `cwd` unless it is absolute already.
pub fn absolute(cwd: &str, path: &str) -> String {
    let windows = cwd.contains('\\') && !cwd.contains('/');
    if is_absolute(path) {
        path.to_owned()
    } else if windows {
        format!(
            "{}\\{}",
            cwd.trim_end_matches('\\'),
            path.replace('/', "\\")
        )
    } else {
        format!("{}/{path}", cwd.trim_end_matches('/'))
    }
}

pub fn is_absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with('/')
        || path.starts_with("\\\\")
        || (bytes.len() > 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'/' | b'\\'))
}

pub fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// `{n} KB`, or `{x.x} MB` from 1024 KB on.
pub fn size_label(bytes: usize) -> String {
    if bytes == 0 {
        return "0 bytes".to_owned();
    }
    let kilobytes = bytes.div_ceil(1024);
    if kilobytes < 1024 {
        format!("{kilobytes} KB")
    } else {
        format!("{:.1} MB", bytes as f64 / (1024. * 1024.))
    }
}

/// A number with a comma between thousands.
pub fn count_label(count: usize) -> String {
    let digits = count.to_string();
    let mut label = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            label.push(',');
        }
        label.push(digit);
    }
    label
}

pub fn tool_button(
    id: impl Into<SharedString>,
    icon: impl Into<Icon>,
    label: impl Into<SharedString>,
    on: bool,
) -> IconButton {
    let label = label.into();
    IconButton::new(id, icon)
        .label(label.clone())
        .tooltip(label)
        .size(ButtonSize::IconSm)
        .variant(if on {
            ButtonVariant::Secondary
        } else {
            ButtonVariant::Ghost
        })
}

/// A quiet button that opens a menu. The shared button cannot hold one.
pub fn menu_button(id: impl Into<ElementId>) -> KitButton {
    KitButton::new(id).ghost().xsmall().h(px(24.))
}

/// Whether the panel lies over the chat instead of beside it (`rightPanelLayout.ts`).
pub fn is_sheet(window: &Window) -> bool {
    f32::from(window.viewport_size().width) <= 980.
}

/// The row of controls over a tab's content (`FILE_SURFACE_SUBHEADER_CLASS`).
pub fn toolbar(theme: &Theme, window: &Window) -> Div {
    let bar = div().flex().flex_none().items_center().gap_1().px_3();
    if is_sheet(window) {
        bar.h(px(40.))
            .border_b_1()
            .border_color(theme.colors.border.opacity(0.6))
    } else {
        bar.h(px(28.)).mb(px(12.))
    }
}

/// A line of small text over the content.
pub fn notice(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .flex_none()
        .px_3()
        .py_1p5()
        .border_b_1()
        .border_color(theme.colors.border.opacity(0.7))
        .bg(theme.colors.muted.opacity(0.4))
        .text_size(theme.typography.text_2xs)
        .text_color(theme.colors.muted_foreground)
        .child(text.into())
}

pub fn message(id: &'static str, text: impl Into<SharedString>, theme: &Theme) -> AnyElement {
    div()
        .id(id)
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .px_5()
        .text_xs()
        .text_center()
        .text_color(theme.colors.muted_foreground.opacity(0.7))
        .child(text.into())
        .into_any_element()
}

/// Why something could not be read, with a way to try again (`FileSurfaceFailure`).
pub fn failed(
    id: &'static str,
    text: impl Into<SharedString>,
    theme: &Theme,
    retry: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .role(Role::Alert)
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_3()
        .px_6()
        .text_xs()
        .text_center()
        .child(
            div()
                .text_color(theme.colors.destructive)
                .child(text.into()),
        )
        .child(
            Button::new(format!("{id}-retry"))
                .label("Try again")
                .size(ButtonSize::Xs)
                .variant(ButtonVariant::Outline)
                .on_click(retry),
        )
        .into_any_element()
}

pub fn loading(id: &'static str, text: impl Into<SharedString>) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .child(
            Spinner::new(id)
                .size(SpinnerSize::Lg)
                .tone(SpinnerTone::Muted)
                .label(text),
        )
        .into_any_element()
}

/// The family of code. The theme's own is a CSS list; the kit holds the one that is installed.
pub fn code_font(cx: &App) -> SharedString {
    cx.theme().mono_font_family.clone()
}

/// About how wide one character of code is; only for room to leave, never for placing text.
pub fn code_column(theme: &Theme) -> f32 {
    f32::from(theme.typography.code_size) * 0.61
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn joins_a_path_the_way_the_server_writes_its_own() {
        assert_eq!(absolute("/work/app/", "src/a.rs"), "/work/app/src/a.rs");
        assert_eq!(absolute("C:\\work", "src/a.rs"), "C:\\work\\src\\a.rs");
        assert_eq!(absolute("/work", "/etc/hosts"), "/etc/hosts");
        assert_eq!(absolute("/work", "D:\\a.txt"), "D:\\a.txt");
    }

    #[test]
    fn writes_sizes_and_counts_like_the_web_app() {
        assert_eq!(size_label(0), "0 bytes");
        assert_eq!(size_label(1), "1 KB");
        assert_eq!(size_label(1025), "2 KB");
        assert_eq!(size_label(1_572_864), "1.5 MB");
        assert_eq!(count_label(7), "7");
        assert_eq!(count_label(1_234_567), "1,234,567");
    }
}
