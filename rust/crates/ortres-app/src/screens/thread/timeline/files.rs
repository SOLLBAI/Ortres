//! The files of a message that are no pictures (`UserFileCard`): a click previews one in the
//! right panel, and the button beside it saves a copy.

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::*;
use ortres_client::store::Row;
use serde_json::Value;

use super::draw::{attached, is_picture, pressable, text};
use super::images::attachment_bytes;
use super::strings;
use super::view::TimelineView;
use crate::live;
use crate::screens::thread::page::PanelTab;
use crate::screens::thread::panel::file::{attachment_path, document};
use crate::ui::{ButtonSize, ButtonVariant, IconButton};

/// The largest file a message can hold.
pub(super) const MOST_BYTES: usize = 256 * 1024 * 1024;

impl TimelineView {
    /// Lines in the bubble, or cards when nothing else was sent.
    pub(super) fn files(&self, item: &Row, as_cards: bool, cx: &mut Context<Self>) -> Option<Div> {
        let mut files = attached(item).filter(|file| !is_picture(file)).peekable();
        files.peek()?;
        let shown: Vec<Div> = files.map(|file| self.file(file, as_cards, cx)).collect();
        Some(div().flex().flex_col().gap_1().children(shown))
    }

    fn file(&self, file: &Value, as_card: bool, cx: &mut Context<Self>) -> Div {
        let theme = &self.theme;
        let colors = theme.colors;
        let name = text(file, "name").to_owned();
        let id = text(file, "id").to_owned();
        let icon = Icon::new(IconName::FileText).size_4().flex_shrink_0();
        let path = attachment_path(&id, &name);
        let open = pressable(
            SharedString::from(format!("file-{id}")),
            strings::preview(&name),
            theme,
        )
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .on_click(cx.listener(move |this, _, _, cx| {
            let path = path.clone();
            this.open_panel(PanelTab::File { path, line: None }, cx);
        }));
        let (saved_id, saved_name) = (id.clone(), name.clone());
        let save = IconButton::new(
            SharedString::from(format!("download-{id}")),
            IconName::Download,
        )
        .label(strings::download(&name))
        .tooltip(strings::download(&name))
        .variant(ButtonVariant::GhostMuted)
        .size(ButtonSize::IconXs)
        .on_click(cx.listener(move |this, _, _, cx| {
            this.download(saved_id.clone(), saved_name.clone(), cx);
        }));
        if !as_card {
            let open = open
                .gap_2()
                .py_1()
                .text_sm()
                .child(icon)
                .child(div().min_w_0().flex_1().truncate().child(name));
            return div()
                .min_w_0()
                .flex()
                .items_center()
                .gap_1()
                .child(open)
                .child(save);
        }
        let kind = name.rsplit_once('.').map(|(_, kind)| kind.to_uppercase());
        let kind = kind.unwrap_or_else(|| strings::FILE.to_owned());
        let size = file.get("sizeBytes").and_then(Value::as_u64);
        let about = match size {
            Some(size) => format!("{kind} · {}", file_size(size)),
            None => kind,
        };
        let tile = div()
            .size_9()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme.sizes.radius_lg)
            .bg(colors.background.opacity(0.6))
            .child(icon);
        let words = div()
            .min_w_0()
            .flex_1()
            .child(
                div()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(name),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child(about),
            );
        div()
            .w(px(256.))
            .max_w_full()
            .flex()
            .items_center()
            .gap_1()
            .py_2()
            .pl_2()
            .pr_1()
            .rounded(theme.sizes.radius_2xl)
            .bg(colors.message_surface)
            .text_color(colors.message_foreground)
            .child(open.gap_3().child(tile).child(words))
            .child(save)
    }

    /// Reads the file, then asks where to put it.
    fn download(&mut self, id: String, name: String, cx: &mut Context<Self>) {
        self.problem = None;
        live::run(
            cx,
            move |data| async move { Ok(attachment_bytes(&data, &id, MOST_BYTES).await) },
            move |this, bytes, cx| {
                match bytes {
                    Ok(Ok(bytes)) => document::save_as(&name, Arc::new(bytes), cx),
                    _ => {
                        this.problem = Some(format!(
                            "{}. {}",
                            strings::download_failed(&name),
                            strings::ATTACHMENT_UNAVAILABLE
                        ));
                    }
                }
                cx.notify();
            },
        );
    }
}

/// `formatBytes`
fn file_size(bytes: u64) -> String {
    let scaled = |value: f64| match value {
        value if value >= 100. => format!("{value:.0}"),
        value if value >= 10. => format!("{value:.1}"),
        value => format!("{value:.2}"),
    };
    if bytes < 1_024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1_024.;
    let mut unit = "KB";
    for next in ["MB", "GB", "TB"] {
        // Rounded first, so 1023.6 KB reads "1.00 MB".
        if value.round() < 1_024. {
            break;
        }
        value /= 1_024.;
        unit = next;
    }
    format!("{} {unit}", scaled(value))
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::file_size;

    #[test]
    fn writes_sizes_as_the_web_app_does() {
        let cases = [
            (1_023, "1023 B"),
            (2_048, "2.00 KB"),
            (20_480, "20.0 KB"),
            (1_048_166, "1.00 MB"),
        ];
        for (bytes, shown) in cases {
            assert_eq!(file_size(bytes), shown);
        }
    }
}
