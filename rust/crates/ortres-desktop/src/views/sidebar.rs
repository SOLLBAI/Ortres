//! The left sidebar: projects and their threads.

use eframe::egui::{RichText, ScrollArea, Ui};

use super::{Action, ViewContext, color};
use crate::unported::Screen;

#[derive(Default)]
pub struct Sidebar {}

impl Sidebar {
    pub fn show(&mut self, ui: &mut Ui, cx: &ViewContext<'_>) -> Option<Action> {
        let muted = color(cx.tokens.muted);
        ui.label(RichText::new(cx.i18n.t("Projects")).color(muted).small());
        let server = cx.server?;
        let shell = server.store.shell();
        let snapshot = shell.snapshot.as_ref()?;
        let session = server.connection.session();
        let mut action = None;
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for project in snapshot.projects.iter() {
                ui.strong(project.str("title").unwrap_or_default());
                let threads = snapshot.threads.iter();
                for thread in threads.filter(|thread| thread.str("projectId") == Some(project.id()))
                {
                    let open = matches!(cx.screen, Screen::Thread { thread_id, .. }
                        if thread_id == thread.id());
                    let title = thread.str("title").unwrap_or_default();
                    if ui.selectable_label(open, title).clicked()
                        && let Some(session) = &session
                    {
                        action = Some(Action::Open(Screen::Thread {
                            environment_id: session.environment_id().to_owned(),
                            thread_id: thread.id().to_owned(),
                        }));
                    }
                }
            }
        });
        action
    }
}
