//! What is written and not sent (`SidebarDraftBlock.tsx`): the new thread's row above the list.

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{SidebarView, strings};
use crate::screens::thread::composer::state::{self, NewDraft};
use crate::shell::navigate;
use crate::ui::{ButtonSize, ButtonVariant, IconButton};

impl SidebarView {
    pub(super) fn render_draft(&self, draft: NewDraft, cx: &mut Context<Self>) -> AnyElement {
        let colors = &self.theme.colors;
        let NewDraft {
            environment,
            project,
            preview,
            attachments,
        } = draft;
        let (project_id, project) = project.unzip();
        let mut query = Vec::new();
        query.extend(project_id.map(|id| format!("project={}", super::encode(&id))));
        if !environment.is_empty() {
            query.push(format!("environment={}", super::encode(&environment)));
        }
        let path = if query.is_empty() {
            "/new".to_owned()
        } else {
            format!("/new?{}", query.join("&"))
        };
        let preview = match (preview.is_empty(), attachments) {
            (false, _) => preview,
            (true, 1) => strings::ATTACHMENT_ONE.to_owned(),
            (true, count) => strings::ATTACHMENTS.replace("{count}", &count.to_string()),
        };
        let top = h_flex()
            .h_5()
            .min_w_0()
            .gap_1p5()
            .child(
                Icon::new(IconName::SquarePen)
                    .size_3()
                    .flex_none()
                    .text_color(colors.sidebar_muted_foreground),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.sidebar_secondary_label)
                    .children(project),
            )
            .child(
                div()
                    .invisible()
                    .group_hover("sidebar-draft", |button| button.visible())
                    .child(
                        IconButton::new("discard-draft", IconName::X)
                            .label(strings::DISCARD_DRAFT)
                            .tooltip(strings::DISCARD_DRAFT)
                            .variant(ButtonVariant::GhostMuted)
                            .size(ButtonSize::IconXs)
                            .on_click(cx.listener(move |_, _, window, cx| {
                                cx.stop_propagation();
                                state::discard_new(&environment, window, cx);
                                cx.notify();
                            })),
                    ),
            );
        v_flex()
            .id(SharedString::from(path.clone()))
            .group("sidebar-draft")
            .mx_2()
            .mb_1p5()
            .px(self.theme.sizes.sidebar_row_content_inset)
            .py_2()
            .gap_0p5()
            .rounded(self.theme.sizes.control_radius)
            .cursor_pointer()
            .bg(colors.sidebar_row_hover)
            .when(self.open_thread.is_none(), |row| {
                row.bg(colors.sidebar_row_active)
            })
            .role(Role::Button)
            .aria_label(format!("{preview}, {}", strings::UNSENT_DRAFT))
            .on_click(move |_, _, cx| navigate(path.clone(), cx))
            .child(top)
            .child(
                div()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(preview),
            )
            .into_any_element()
    }
}
