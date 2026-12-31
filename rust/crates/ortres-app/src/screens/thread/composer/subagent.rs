//! What stands in place of the box on an agent's own subagent thread, which takes no messages:
//! `ProviderSubagentBar.tsx`.

use gpui_kit::assets::IconName;
use gpui_kit::*;
use ortres_client::provider_skills::{find_provider, text};
use ortres_client::side_thread::{
    RelationshipToParent, SideThreadComposer, SideThreadLineage, side_thread_composer,
    side_thread_kind_of,
};
use ortres_client::store::Row;

use super::model::catalog::find_model;
use super::state::Composer;
use super::strings as copy;
use crate::screens::thread::panel::related::child_work::ChildWork;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant};

/// The parent of a thread that the provider started by itself and alone writes in.
fn read_only_parent(thread: &Row) -> Option<Option<String>> {
    let lineage = thread.get("lineage")?;
    let relationship = match lineage.get("relationshipToParent")?.as_str()? {
        "subagent" => RelationshipToParent::Subagent,
        _ => RelationshipToParent::Fork,
    };
    let parent = text(lineage, "parentThreadId").map(str::to_owned);
    let lineage = SideThreadLineage {
        parent_thread_id: parent.clone(),
        relationship_to_parent: Some(relationship),
        side_chat: lineage.get("sideChat").and_then(|value| value.as_bool()),
    };
    let kind = side_thread_kind_of(Some((&lineage, thread.str("creationSource"))))?;
    (side_thread_composer(kind) == SideThreadComposer::ReadOnly).then_some(parent)
}

impl Composer {
    pub(super) fn draw_subagent_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let thread = &self.seen.as_ref()?.projection.as_ref()?.thread;
        let parent = read_only_parent(thread)?;
        let selection = self.selection(cx);
        let config = self.config(cx);
        let ids = selection
            .as_ref()
            .and_then(|selection| text(selection, "instanceId").zip(text(selection, "model")));
        let model = ids.map(|(instance, slug)| {
            let known = config.as_deref().and_then(|config| {
                let model = find_model(config, instance, slug)?;
                text(model, "name")
            });
            known.unwrap_or(slug).to_owned()
        });
        let driver = ids
            .and_then(|(instance, _)| text(find_provider(config.as_deref()?, instance)?, "driver"));
        let thread_id = self.thread_id()?.to_owned();
        let work = (driver == Some("antigravity")).then(|| {
            Button::new("subagent-work")
                .label(copy::SUBAGENT_WORK)
                .icon(IconName::ListTree)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm)
                .on_click(move |_, window, cx| ChildWork::open(&thread_id, window, cx))
        });
        let environment = self.environment_id().to_owned();
        let open_parent = parent.map(|parent| {
            Button::new("subagent-parent")
                .label(copy::OPEN_PARENT)
                .icon(IconName::ArrowUpLeft)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm)
                .on_click(move |_, _, cx| {
                    crate::shell::navigate(format!("/{environment}/{parent}"), cx);
                })
        });
        let theme = Theme::installed(cx);
        let (colors, sizes) = (theme.colors, theme.sizes);
        let bar = div()
            .w_full()
            .max_w(sizes.chat_content_max_width)
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .rounded(sizes.radius_2xl)
            .border_1()
            .border_color(colors.border)
            .text_sm()
            .children(model.map(|model| div().min_w_0().truncate().child(model)))
            .child(div().flex_1())
            .child(
                div()
                    .text_color(colors.muted_foreground)
                    .child(copy::RUNS_ON_ITS_OWN),
            )
            .children(work)
            .children(open_parent);
        let page = div().w_full().px(sizes.workspace_gutter).pb_4();
        Some(page.flex().justify_center().child(bar).into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use serde_json::json;

    use super::*;

    #[test]
    fn only_a_thread_the_provider_started_is_read_only() {
        let row = |source: &str| {
            Row::from(json!({
                "id": "c",
                "creationSource": source,
                "lineage": { "parentThreadId": "p", "relationshipToParent": "subagent" },
            }))
        };
        assert_eq!(
            read_only_parent(&row("provider")),
            Some(Some("p".to_owned()))
        );
        assert_eq!(read_only_parent(&row("mcp")), None);
    }
}
