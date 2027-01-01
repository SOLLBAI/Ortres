//! What stands above the box of a new thread: the wordmark and the project the thread is about,
//! from `DraftHeroHeadline.tsx` and `DraftHeroProjectHeading.tsx`.

use gpui_kit::component::input::{Enter, Escape, Input, MoveDown, MoveUp};
use gpui_kit::*;

use super::draft::Notice;
use super::popup::{Choice, Edge, PopupKind, anchored, step};
use super::state::Composer;
use super::strings as copy;
use crate::screens::add_project;
use crate::screens::thread::page::NewThread;
use crate::theme::Theme;
use crate::theme::wordmark::wordmark;
use crate::ui::{Button, ButtonSize, InlineButton, InlineButtonTone};
use ortres_client::store::Row;
use serde_json::json;

impl Composer {
    pub(super) fn draw_hero(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let has_projects = !self.projects().is_empty();
        let is_loaded = (self.shell.as_ref()).is_some_and(|shell| shell.snapshot.is_some());
        let color = Theme::installed(cx).colors.foreground;
        let row = div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_center()
            .pb_4()
            .text_color(color);
        if !has_projects {
            // Before the list has come, nothing is known to be missing.
            let words = if is_loaded {
                copy::ADD_TO_START
            } else {
                copy::HERO_PLAIN
            };
            let row = row.gap_3().text_3xl().child(words);
            if !is_loaded {
                return row.into_any_element();
            }
            let add = Button::new("new-thread-add-project")
                .label(copy::ADD_PROJECT)
                .size(ButtonSize::Sm)
                .on_click(|_, window, cx| {
                    add_project::open(add_project::Start::Machine, window, cx);
                });
            return row.child(add).into_any_element();
        }
        let name = self
            .project
            .as_ref()
            .and_then(|project| project.str("title").map(str::to_owned));
        let has_project = name.is_some();
        let name = name.unwrap_or_else(|| copy::CHOOSE_PROJECT.to_owned());
        let popup = self
            .popup_is(&PopupKind::Projects)
            .then(|| self.draw_projects(cx));
        let picker = InlineButton::new("new-thread-project", name)
            .tone(InlineButtonTone::Picker)
            .on_click(cx.listener(|this, _, window, cx| {
                let search = Some(copy::SEARCH_PROJECTS);
                this.toggle_popup(PopupKind::Projects, search, window, cx);
            }));
        let picker = anchored(picker, Edge::Left, popup);
        let scratch = self.scratch_offer(cx);
        if !has_project {
            let row = row.gap_2().text_3xl().child(picker).child(copy::TO_START);
            return row
                .children(scratch.map(|offer| div().w_full().flex().justify_center().child(offer)))
                .into_any_element();
        }
        row.flex_col()
            // The picture would else be as high as it was drawn, 148, and sit in the middle.
            .child(wordmark(cx).h(px(92.)))
            .child(
                div()
                    .mt_2()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_1()
                    .text_sm()
                    .text_color(color.opacity(0.7))
                    .child(copy::HERO)
                    .child(picker)
                    .child("?"),
            )
            .children(scratch)
            .into_any_element()
    }

    /// "or start without a project": where the environment has a folder for that and the thread
    /// is about another one.
    fn scratch_offer(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.is_connected(cx) || !self.can_operate(cx) {
            return None;
        }
        let config = self.config(cx)?;
        let root = config["scratchWorkspaceRoot"].as_str()?;
        let project = self.project.as_ref();
        if project.and_then(|project| project.str("workspaceRoot")) == Some(root) {
            return None;
        }
        let offer = InlineButton::new("new-thread-scratch", copy::WITHOUT_PROJECT)
            .tone(InlineButtonTone::Muted)
            .on_click(cx.listener(|this, _, _, cx| this.start_scratch(cx)));
        Some(div().mt_2().h_6().text_sm().child(offer))
    }

    fn start_scratch(&mut self, cx: &mut Context<Self>) {
        let asked = self.project.as_ref().map(|project| project.id().to_owned());
        self.ask(
            cx,
            |data| async move {
                let call = data.call(None, "projects.ensureScratch", json!({}));
                Ok(call.await?)
            },
            move |this, reply, window, cx| {
                // Another project was picked meanwhile.
                if this.project.as_ref().map(Row::id) != asked.as_deref() {
                    return;
                }
                let reply = match reply {
                    Ok(reply) => reply,
                    Err(error) => {
                        let notice = Notice::error(copy::SCRATCH_FAILED).detail(error.to_string());
                        this.report(notice, window, cx);
                        return;
                    }
                };
                let (Some(context), Some(id)) = (this.context(), reply["projectId"].as_str())
                else {
                    return;
                };
                let next = NewThread {
                    project_id: Some(id.to_owned()),
                    ..NewThread::default()
                };
                context.update(cx, |context, cx| context.set_new_thread(next, cx));
                this.follow_project(cx);
            },
        );
    }

    /// The projects whose name has what is typed into the list's search.
    fn found_projects(&self, cx: &App) -> Vec<Row> {
        let query = self.popup.as_ref().map(|popup| popup.query(cx));
        let projects = self.projects().iter();
        projects
            .filter(|project| {
                let title = project.str("title").unwrap_or_default();
                is_found(title, query.as_deref().unwrap_or_default())
            })
            .cloned()
            .collect()
    }

    fn draw_projects(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::installed(cx);
        let (colors, sizes) = (theme.colors, theme.sizes);
        let chosen = self.project.as_ref().map(|project| project.id().to_owned());
        let rows: Vec<Choice> = self
            .found_projects(cx)
            .iter()
            .map(|project| {
                let choice = Choice::new(project.str("title").unwrap_or_default().to_owned())
                    .checked(chosen.as_deref() == Some(project.id()));
                match project.str("workspaceRoot") {
                    Some(root) => choice.tip(root.to_owned()),
                    None => choice,
                }
            })
            .collect();
        let count = rows.len();
        let popup = self.popup.as_ref();
        let highlighted = popup.map_or(0, |popup| popup.highlighted);
        let search = popup.and_then(|popup| popup.search.clone());
        let id = "new-thread-projects";
        let list = self.choice_rows(id, rows, highlighted, Self::pick_project, cx);
        let surface = div()
            .id(id)
            .w(px(288.))
            .rounded(sizes.radius_lg)
            .border_1()
            .border_color(colors.border)
            .bg(colors.popover)
            .text_color(colors.popover_foreground)
            .text_sm()
            .shadow_lg()
            .overflow_hidden();
        self.popup_frame(surface, cx)
            .role(Role::Menu)
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                this.close_popup(window, cx);
            }))
            .capture_action(cx.listener(move |this, _: &Enter, window, cx| {
                cx.stop_propagation();
                if highlighted < count {
                    this.pick_project(highlighted, window, cx);
                }
            }))
            .capture_action(cx.listener(move |this, _: &MoveUp, _, cx| {
                this.step_popup("up", count, cx);
            }))
            .capture_action(cx.listener(move |this, _: &MoveDown, _, cx| {
                this.step_popup("down", count, cx);
            }))
            .children(search.map(|search| {
                let field = Input::new(&search).appearance(false).bordered(false);
                div()
                    .px_1()
                    .py_1()
                    .border_b_1()
                    .border_color(colors.border)
                    .child(field)
            }))
            .child(if count == 0 {
                div()
                    .p_2()
                    .text_center()
                    .text_color(colors.muted_foreground)
                    .child(copy::NO_MATCHING_PROJECTS)
                    .into_any_element()
            } else {
                div()
                    .id("new-thread-project-rows")
                    .max_h(px(280.))
                    .overflow_y_scroll()
                    .child(list)
                    .into_any_element()
            })
            .into_any_element()
    }

    fn step_popup(&mut self, key: &str, count: usize, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if let Some(popup) = &mut self.popup
            && let Some(next) = step(key, popup.highlighted, count)
        {
            popup.highlighted = next;
            cx.notify();
        }
    }

    fn pick_project(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(project) = self.found_projects(cx).get(index).cloned() {
            self.project = Some(project);
            // The new project has its own defaults.
            self.picks = Default::default();
            self.tell_project(cx);
        }
        self.close_popup(window, cx);
    }
}

fn is_found(title: &str, query: &str) -> bool {
    title.to_lowercase().contains(&query.trim().to_lowercase())
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn the_search_finds_a_project_by_a_part_of_its_name() {
        assert!(is_found("Ortres", "tre "));
        assert!(is_found("Ortres", ""));
        assert!(!is_found("Ortres", "web"));
    }
}
