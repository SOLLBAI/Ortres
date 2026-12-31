//! What stands above the box of a new thread: the question and the project it is about, from
//! `DraftHeroHeadline.tsx`.

use gpui_kit::*;

use super::popup::{Choice, Edge, PopupKind, anchored};
use super::state::Composer;
use super::strings as copy;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant};

impl Composer {
    pub(super) fn draw_hero(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let has_projects = !self.projects().is_empty();
        let is_loaded = (self.shell.as_ref()).is_some_and(|shell| shell.snapshot.is_some());
        let theme = Theme::installed(cx);
        let color = theme.colors.foreground;
        let row = div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_center()
            .gap_2()
            .pb_6()
            .text_2xl()
            .text_color(color);
        if !has_projects {
            // Before the list has come, nothing is known to be missing.
            let words = if is_loaded {
                copy::ADD_TO_START
            } else {
                copy::HERO_PLAIN
            };
            let row = row.child(words);
            if !is_loaded {
                return row.into_any_element();
            }
            let add = Button::new("new-thread-add-project")
                .label(copy::ADD_PROJECT)
                .size(ButtonSize::Sm)
                .on_click(|_, _, cx| crate::shell::navigate(copy::PROJECT_SETTINGS_PATH, cx));
            return row.child(add).into_any_element();
        }
        let name = self
            .project
            .as_ref()
            .and_then(|project| project.str("title"));
        let name = name.unwrap_or(copy::CHOOSE_PROJECT).to_owned();
        let popup = self.popup_is(&PopupKind::Projects).then(|| {
            let chosen = self.project.as_ref().map(|project| project.id().to_owned());
            let rows = self.projects().iter().map(|project| {
                let choice = Choice::new(project.str("title").unwrap_or_default().to_owned())
                    .checked(chosen.as_deref() == Some(project.id()));
                match project.str("workspaceRoot") {
                    Some(root) => choice.description(root.to_owned()),
                    None => choice,
                }
            });
            self.choices(
                "new-thread-projects",
                rows.collect(),
                Self::pick_project,
                cx,
            )
        });
        let picker = Button::new("new-thread-project")
            .label(name)
            .aria_label(copy::CHOOSE_PROJECT)
            .variant(ButtonVariant::Outline)
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_popup(PopupKind::Projects, None, window, cx);
            }));
        row.child(copy::HERO)
            .child(anchored(picker, Edge::Left, popup))
            .child("?")
            .into_any_element()
    }

    fn pick_project(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(project) = self.projects().get(index).cloned() {
            self.project = Some(project);
            // The new project has its own defaults.
            self.picks = Default::default();
        }
        self.close_popup(window, cx);
    }
}
