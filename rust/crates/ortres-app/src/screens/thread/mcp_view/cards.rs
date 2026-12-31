//! The cards of a rendered page and of an app that cannot be shown.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::*;
use serde_json::json;

use super::read::Page;
use super::strings;
use crate::data::DataError;
use crate::live;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant};

/// The server signs an address for the page and serves it sandboxed, so a browser can have it.
/// `failed` says so when it gives none.
pub fn open_in_browser<V: 'static>(
    page: &Page,
    failed: impl FnOnce(&mut V, &mut Context<V>) + 'static,
    cx: &mut Context<V>,
) {
    let name: String = page
        .title
        .chars()
        .map(|letter| {
            let is_kept = letter.is_alphanumeric() || " -_.".contains(letter);
            if is_kept { letter } else { '-' }
        })
        .take(120)
        .collect();
    let payload = json!({"resource": {
        "_tag": "attachment",
        "attachmentId": page.attachment,
        "fileName": format!("{}.html", name.trim()),
        "mimeType": "text/html",
        "disposition": "inline",
    }});
    live::run(
        cx,
        move |data| async move {
            let request = data.call(None, "assets.createUrl", payload);
            let reply = tokio::time::timeout(Duration::from_secs(30), request);
            let reply = reply.await.map_err(|_| DataError::NotConnected)??;
            let session = data.environment(None)?.session();
            let session = session.ok_or(DataError::NotConnected)?;
            let url = reply["relativeUrl"].as_str().unwrap_or_default();
            Ok(session.http().asset_address(url))
        },
        move |this, address, cx| match address {
            Ok(Some(address)) => cx.open_url(address.as_str()),
            _ => failed(this, cx),
        },
    );
}

fn card(theme: &Theme) -> Div {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .px_3()
        .py_2()
        .rounded(theme.sizes.radius_lg)
        .border_1()
        .border_color(theme.colors.border)
        .text_xs()
        .text_color(theme.colors.muted_foreground)
}

pub fn page_card(
    id: SharedString,
    page: &Page,
    theme: &Theme,
    open: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let button = Button::new(id)
        .label(strings::OPEN_FULL_SCREEN)
        .icon(IconName::Maximize2)
        .variant(ButtonVariant::Outline)
        .size(ButtonSize::Xs)
        .on_click(open);
    card(theme)
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(theme.colors.foreground)
                .child(page.title.clone()),
        )
        .child(div().flex_shrink_0().child(button))
}

pub fn app_card(server: &str, theme: &Theme) -> Div {
    card(theme)
        .justify_center()
        .child(strings::unable_to_load_app(server))
}
