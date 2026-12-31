//! The files that define this server's workflows (`WorkflowDefinitionEditor.tsx`): the list of
//! them, or one in an editor. A file the folder does not have yet exists once it is saved.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::input::{Editor, EditorState, Escape, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::Deserialize;
use serde_json::{Value, json};

use super::strings;
use crate::live::{self, Live};
use crate::screens::thread::panel::shared::failure;
use crate::screens::workflows::run::pressable;
use crate::shell::Proceed;
use crate::theme::Theme;
use crate::ui::{AlertDialog, Button, ButtonSize, ButtonVariant, InputField, InputSize};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiskChange {
    Follow,
    Stale,
    Ignore,
}

/// `diskChange`: what a new version of the file means for an editor holding `baseline`.
pub fn disk_change(source: &str, baseline: &str, dirty: bool, saving: Option<&str>) -> DiskChange {
    if let Some(saving) = saving {
        return if source == saving {
            DiskChange::Ignore
        } else {
            DiskChange::Stale
        };
    }
    if source == baseline {
        DiskChange::Ignore
    } else if dirty {
        DiskChange::Stale
    } else {
        DiskChange::Follow
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Problem {
    pub message: String,
    pub line: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct File {
    pub name: String,
    pub source: String,
    pub workflows: Vec<String>,
    pub problems: Vec<Problem>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Files {
    pub directory: String,
    pub single: bool,
    pub files: Vec<File>,
    pub problems: Vec<Problem>,
    pub revision: u64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Change {
    changed: bool,
    problems: Vec<Problem>,
}

/// Where the person wants to go from the open file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leave {
    Runs,
    Files,
}

/// The person left the definitions for the runs.
pub struct Left;

struct Surface {
    name: String,
    editor: Entity<EditorState>,
    /// What the draft started from. The file on disk moving past it is someone else's edit.
    baseline: String,
    /// The file as this editor last took note of it, so only a real change is acted on.
    seen: String,
    /// Which change on disk is not settled yet; each one is its own, even with the same text.
    stale: Option<u64>,
    changes: u64,
    problems: Vec<Problem>,
    /// The last save wrote the file, so its problems are why it does not run.
    written: bool,
    failure: Option<String>,
    /// The text a save in flight is writing.
    saving: Option<String>,
    saved_once: bool,
    _changes: Subscription,
}

/// What the last delete said, on the page it belongs to.
struct Refusal {
    at: Option<String>,
    problems: Vec<Problem>,
    deleted: bool,
}

pub struct Definitions {
    theme: Theme,
    files: Option<Files>,
    error: Option<String>,
    open: Option<String>,
    surface: Option<Surface>,
    naming: Option<Entity<InputState>>,
    refusal: Option<Refusal>,
    deleting: bool,
    confirm_delete: bool,
    leaving: Option<Leave>,
    /// Where the person was going, away from the page, when it asked about the draft.
    away: Option<Proceed>,
    revision: u64,
}

impl EventEmitter<Left> for Definitions {}

fn may(method: &str, cx: &App) -> bool {
    // Without a server there is nothing to refuse; only recorded files show then.
    let data = Live::get(cx).and_then(Live::data);
    let environment = data.and_then(|data| data.environment(None).ok());
    environment.is_none_or(|it| it.check_permission(method, &Value::Null).is_ok())
}

impl Definitions {
    pub fn new(theme: Theme, open: Option<String>, cx: &mut Context<Self>) -> Self {
        let mut definitions = Self::empty(theme, open);
        definitions.fetch(cx);
        definitions
    }

    fn empty(theme: Theme, open: Option<String>) -> Self {
        Self {
            theme,
            files: None,
            error: None,
            open,
            surface: None,
            naming: None,
            refusal: None,
            deleting: false,
            confirm_delete: false,
            leaving: None,
            away: None,
            revision: 0,
        }
    }

    /// The files of the recorded run, without a server.
    pub fn recorded(theme: Theme) -> Self {
        let files = crate::screens::workflows::run::recorded().files;
        Self {
            files: serde_json::from_value(files).ok(),
            ..Self::empty(theme, None)
        }
    }

    /// A new file that is not on disk yet, so its draft counts as changes.
    #[cfg(test)]
    pub(super) fn begin_draft(&mut self) {
        self.files = Some(Files::default());
        self.open = Some("new.ts".into());
    }

    pub fn file(&self) -> Option<&str> {
        self.open.as_deref()
    }

    /// The server loaded its folder again.
    pub fn revised(&mut self, revision: u64, cx: &mut Context<Self>) {
        if self.revision != revision {
            self.revision = revision;
            self.fetch(cx);
        }
    }

    fn fetch(&mut self, cx: &mut Context<Self>) {
        live::call(
            cx,
            "workflows.getDefinition",
            json!({}),
            |this: &mut Self, answer, cx| {
                match answer.map(serde_json::from_value::<Files>) {
                    Ok(Ok(files)) => {
                        this.files = Some(files);
                        this.error = None;
                    }
                    Ok(Err(error)) => this.error = Some(error.to_string()),
                    Err(error) => this.error = Some(failure(&error)),
                }
                cx.notify();
            },
        );
    }

    pub(super) fn dirty(&self, cx: &App) -> bool {
        self.surface
            .as_ref()
            .is_some_and(|it| it.editor.read(cx).value().as_ref() != it.baseline.as_str())
    }

    pub fn open(&mut self, file: Option<String>, cx: &mut Context<Self>) {
        self.open = file;
        self.surface = None;
        self.refusal = None;
        self.naming = None;
        cx.notify();
    }

    fn go(&mut self, to: Leave, cx: &mut Context<Self>) {
        self.leaving = None;
        match to {
            Leave::Files => self.open(None, cx),
            Leave::Runs => cx.emit(Left),
        }
    }

    /// Leaving with an unsaved draft asks first.
    pub(super) fn leave(&mut self, to: Leave, cx: &mut Context<Self>) {
        if self.dirty(cx) {
            self.leaving = Some(to);
            cx.notify();
        } else {
            self.go(to, cx);
        }
    }

    pub(super) fn ask_away(&mut self, go: Proceed, cx: &mut Context<Self>) {
        self.away = Some(go);
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let dirty = self.dirty(cx);
        let may_save = may("workflows.saveDefinition", cx);
        let deleting = self.deleting;
        let Some(surface) = &mut self.surface else {
            return;
        };
        if !dirty || deleting || surface.saving.is_some() || !may_save {
            return;
        }
        let source = surface.editor.read(cx).value().to_string();
        // Saving over a change that was already shown is a choice; one that lands while this
        // save is out stays shown.
        let overwrote = surface.stale;
        surface.saving = Some(source.clone());
        surface.failure = None;
        let name = surface.name.clone();
        let payload = json!({ "name": name, "source": source });
        live::call(
            cx,
            "workflows.saveDefinition",
            payload,
            move |this: &mut Self, answer, cx| {
                let Some(surface) = this.surface.as_mut().filter(|it| it.name == name) else {
                    return;
                };
                surface.saving = None;
                let answer = answer.map(serde_json::from_value::<Change>);
                match answer {
                    Ok(Ok(change)) => {
                        surface.problems = change.problems;
                        surface.written = change.changed;
                        if change.changed {
                            surface.baseline = source;
                            if surface.stale == overwrote {
                                surface.stale = None;
                            }
                            surface.saved_once = true;
                            this.fetch(cx);
                        }
                    }
                    Ok(Err(error)) => surface.failure = Some(error.to_string()),
                    Err(error) => surface.failure = Some(failure(&error)),
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn delete(&mut self, cx: &mut Context<Self>) {
        self.confirm_delete = false;
        let Some(name) = self.open.clone() else {
            return;
        };
        self.deleting = true;
        live::call(
            cx,
            "workflows.deleteDefinition",
            json!({ "name": name }),
            move |this: &mut Self, answer, cx| {
                this.deleting = false;
                match answer.map(serde_json::from_value::<Change>) {
                    Ok(Ok(change)) => {
                        if change.changed {
                            this.open(None, cx);
                            this.fetch(cx);
                        }
                        this.refusal = (!change.problems.is_empty()).then(|| Refusal {
                            at: (!change.changed).then(|| name.clone()),
                            problems: change.problems,
                            deleted: change.changed,
                        });
                    }
                    other => {
                        let message = match other {
                            Ok(Err(error)) => error.to_string(),
                            Err(error) => failure(&error),
                            Ok(Ok(_)) => String::new(),
                        };
                        this.refusal = Some(Refusal {
                            at: Some(name.clone()),
                            problems: vec![Problem {
                                message,
                                line: None,
                            }],
                            deleted: false,
                        });
                    }
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        let Some(input) = &self.naming else {
            return;
        };
        let wanted = input.read(cx).value().trim().to_owned();
        if wanted.is_empty() {
            return;
        }
        let known = [".ts", ".mts", ".js", ".mjs"]
            .iter()
            .any(|end| wanted.ends_with(end));
        let name = if known {
            wanted
        } else {
            format!("{wanted}.ts")
        };
        self.open(Some(name), cx);
    }

    fn name_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder(strings::FILE_NAME_PLACEHOLDER));
        cx.subscribe(&input, |this, _, event, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.create(cx);
            }
        })
        .detach();
        input.update(cx, |input, cx| input.focus(window, cx));
        self.naming = Some(input);
        cx.notify();
    }

    /// The status of the open file and what can be done with it, for the page's header.
    pub(super) fn actions(&mut self, cx: &mut Context<Self>) -> Div {
        let row = div().flex().flex_shrink_0().items_center().gap_2();
        let Some(surface) = &self.surface else {
            return row;
        };
        let dirty = self.dirty(cx);
        let saving = surface.saving.is_some();
        let can_save = may("workflows.saveDefinition", cx);
        let status = if saving {
            Some(strings::CHECKING)
        } else if dirty {
            Some(strings::UNSAVED_CHANGES)
        } else if surface.saved_once && surface.problems.is_empty() {
            Some(strings::SAVED_AND_RUNNING)
        } else {
            None
        };
        let status = if can_save {
            status
        } else {
            Some(strings::READ_ONLY)
        };
        let on_disk = self.files.as_ref().is_some_and(|files| {
            !files.single && files.files.iter().any(|file| file.name == surface.name)
        });
        row.children(status.map(|status| {
            div()
                .text_xs()
                .text_color(self.theme.colors.muted_foreground)
                .child(status)
        }))
        .when(can_save && on_disk, |row| {
            row.child(
                Button::new("workflow-file-delete")
                    .label(strings::DELETE)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Sm)
                    .disabled(saving || self.deleting)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.confirm_delete = true;
                        cx.notify();
                    })),
            )
        })
        .when(can_save, |row| {
            row.child(
                Button::new("workflow-file-save")
                    .label(strings::SAVE)
                    .size(ButtonSize::Sm)
                    .disabled(!dirty || saving || self.deleting)
                    .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
            )
        })
    }

    /// Opens the editor on the file, and follows it on disk while nothing is typed.
    fn follow_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(files), Some(name)) = (&self.files, &self.open) else {
            return;
        };
        let source = files
            .files
            .iter()
            .find(|file| file.name == *name)
            .map(|file| file.source.clone());
        if self.surface.is_none() {
            let draft = source
                .clone()
                .unwrap_or_else(|| strings::NEW_FILE_TEMPLATE.to_owned());
            let editor = cx.new(|cx| {
                EditorState::new(window, cx)
                    .line_number(true)
                    .searchable(true)
                    .default_value(draft)
            });
            let changes = cx.subscribe(&editor, |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            });
            let source = source.unwrap_or_default();
            self.surface = Some(Surface {
                name: name.clone(),
                editor,
                baseline: source.clone(),
                seen: source,
                stale: None,
                changes: 0,
                problems: Vec::new(),
                written: false,
                failure: None,
                saving: None,
                saved_once: false,
                _changes: changes,
            });
            // The header holds the status and the actions.
            cx.notify();
            return;
        }
        let source = source.unwrap_or_default();
        let dirty = self.dirty(cx);
        let Some(surface) = &mut self.surface else {
            return;
        };
        if source == surface.seen {
            return;
        }
        surface.seen = source.clone();
        match disk_change(&source, &surface.baseline, dirty, surface.saving.as_deref()) {
            DiskChange::Stale => {
                surface.changes += 1;
                surface.stale = Some(surface.changes);
            }
            DiskChange::Follow => self.adopt(window, cx),
            DiskChange::Ignore => {}
        }
    }

    fn adopt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(surface) = &mut self.surface else {
            return;
        };
        surface.baseline = surface.seen.clone();
        surface.problems.clear();
        surface.stale = None;
        let source = surface.seen.clone();
        surface
            .editor
            .update(cx, |editor, cx| editor.set_value(source, window, cx));
        cx.notify();
    }

    fn problem_list(&self, title: &str, problems: &[Problem]) -> Div {
        let colors = self.theme.colors;
        div()
            .flex_shrink_0()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.destructive.opacity(0.04))
            .text_xs()
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.error_foreground)
                    .child(title.to_owned()),
            )
            .children(problems.iter().map(|problem| {
                let line = problem.line.map(|line| {
                    div()
                        .flex_shrink_0()
                        .text_color(colors.foreground)
                        .child(strings::LINE.replace("{line}", &line.to_string()))
                });
                div()
                    .mt_1()
                    .flex()
                    .gap_1()
                    .text_color(colors.muted_foreground)
                    .children(line)
                    .child(div().min_w_0().flex_1().child(problem.message.clone()))
            }))
    }

    fn status_line(&self, text: impl Into<SharedString>) -> Div {
        div()
            .p_6()
            .text_sm()
            .text_color(self.theme.colors.muted_foreground)
            .child(text.into())
    }

    fn file_view(&mut self, cx: &mut Context<Self>) -> Div {
        let Some(surface) = &self.surface else {
            return div();
        };
        let colors = self.theme.colors;
        let file = self
            .files
            .iter()
            .flat_map(|it| &it.files)
            .find(|file| file.name == surface.name);
        let on_disk = file.map_or(&[][..], |file| &file.problems);
        let editor = surface.editor.clone();
        let can_save = may("workflows.saveDefinition", cx);
        let dirty = self.dirty(cx);
        let stale = surface.stale.is_some().then(|| {
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap_3()
                .px_4()
                .py_2()
                .border_b_1()
                .border_color(colors.border)
                .text_xs()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(colors.muted_foreground)
                        .child(strings::FILE_CHANGED_DISK),
                )
                .child(
                    Button::new("workflow-file-adopt")
                        .label(strings::LOAD_FILE_DROP_CHANGES)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Xs)
                        .disabled(surface.saving.is_some())
                        .on_click(cx.listener(|this, _, window, cx| this.adopt(window, cx))),
                )
        });
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .children(stale)
            .children(
                (!on_disk.is_empty() && surface.problems.is_empty())
                    .then(|| self.problem_list(strings::FILE_DOES_NOT_LOAD, on_disk)),
            )
            .children((!surface.problems.is_empty()).then(|| {
                let title = if surface.written {
                    strings::SAVED_NOT_RUNNING
                } else {
                    strings::NOT_SAVED
                };
                self.problem_list(title, &surface.problems)
            }))
            .children(surface.failure.clone().map(|message| {
                self.problem_list(
                    strings::COULD_NOT_SAVE,
                    &[Problem {
                        message,
                        line: None,
                    }],
                )
            }))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .text_size(self.theme.typography.code_size)
                    .child(
                        Editor::new(&editor)
                            .h(relative(1.))
                            .appearance(false)
                            .bordered(false)
                            // A draft stays editable while the permission is briefly unknown.
                            .readonly(!(can_save || dirty))
                            .aria_label(surface.name.clone()),
                    ),
            )
    }

    fn file_list(&mut self, cx: &mut Context<Self>) -> Div {
        let Some(files) = &self.files else {
            return div();
        };
        let theme = &self.theme;
        let colors = theme.colors;
        let new_file =
            (!files.single && may("workflows.saveDefinition", cx)).then(|| match &self.naming {
                None => div().child(
                    Button::new("workflow-new-file")
                        .icon(IconName::Plus)
                        .label(strings::NEW_FILE)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(|this, _, window, cx| this.name_file(window, cx))),
                ),
                Some(input) => div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                        this.naming = None;
                        cx.notify();
                    }))
                    .child(
                        div().w(px(192.)).child(
                            InputField::new("workflow-file-name", input.clone())
                                .size(InputSize::Sm)
                                .aria_label(strings::FILE_NAME),
                        ),
                    )
                    .child(
                        Button::new("workflow-file-create")
                            .label(strings::CREATE)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(|this, _, _, cx| this.create(cx))),
                    ),
            });
        let intro = div()
            .flex()
            .items_start()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child(intro_text(&files.directory, theme)),
            )
            .children(new_file);
        let list = if files.files.is_empty() {
            div()
                .p_6()
                .border_1()
                .border_dashed()
                .border_color(colors.border)
                .rounded(theme.sizes.radius_lg)
                .text_center()
                .text_sm()
                .text_color(colors.muted_foreground)
                .child(strings::NO_WORKFLOWS_YET)
        } else {
            let rows = files.files.iter().enumerate().map(|(at, file)| {
                let defines = if file.workflows.is_empty() {
                    strings::DEFINES_NO_WORKFLOWS.to_owned()
                } else {
                    let names: Vec<&str> = file
                        .workflows
                        .iter()
                        .map(|tag| tag.rsplit_once('@').map_or(tag.as_str(), |it| it.0))
                        .collect();
                    names.join(", ")
                };
                let name = file.name.clone();
                pressable(("workflow-file", at), file.name.clone(), theme)
                    .flex()
                    .items_center()
                    .gap_3()
                    .rounded_none()
                    .px_3()
                    .py_2p5()
                    .when(at > 0, |row| row.border_t_1().border_color(colors.border))
                    .hover(move |style| style.bg(colors.accent.opacity(0.5)))
                    .child(
                        Icon::new(IconName::FileCodeCorner)
                            .size_4()
                            .text_color(colors.muted_foreground),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .font_family(theme.typography.code_font_family.clone())
                                    .text_sm()
                                    .child(file.name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .child(defines),
                            ),
                    )
                    .when(!file.problems.is_empty(), |row| {
                        row.child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(colors.error_foreground)
                                .child(strings::DOES_NOT_LOAD),
                        )
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open(Some(name.clone()), cx);
                    }))
            });
            div()
                .border_1()
                .border_color(colors.border)
                .rounded(theme.sizes.radius_lg)
                .children(rows)
        };
        div().flex_1().min_h_0().child(
            div().size_full().overflow_y_scrollbar().child(
                div()
                    .mx_auto()
                    .w_full()
                    .max_w(px(768.))
                    .p_6()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(intro)
                    .child(list),
            ),
        )
    }

    /// The dialogs: deleting a file, and leaving one with changes.
    fn dialogs(&self, cx: &mut Context<Self>) -> [AlertDialog; 2] {
        let view = cx.weak_entity();
        let close = move |cx: &mut App| {
            let _ = view.update(cx, |this, cx| {
                this.confirm_delete = false;
                this.leaving = None;
                this.away = None;
                cx.notify();
            });
        };
        let file = self.open.clone().unwrap_or_default();
        let delete = AlertDialog::new("workflow-delete")
            .open(self.confirm_delete)
            .title(strings::DELETE_FILE.replace("{file}", &file))
            .cancel_label(strings::CANCEL)
            .confirm_label(strings::CONFIRM)
            .destructive(true)
            .on_cancel({
                let close = close.clone();
                move |_, _, cx| close(cx)
            })
            .on_confirm({
                let view = cx.weak_entity();
                move |_, _, cx| {
                    let _ = view.update(cx, |this, cx| this.delete(cx));
                }
            });
        let leave = AlertDialog::new("workflow-leave")
            .open(self.leaving.is_some() || self.away.is_some())
            .title(strings::LEAVE_WITHOUT_SAVING)
            .cancel_label(strings::CANCEL)
            .confirm_label(strings::CONFIRM)
            .destructive(true)
            .on_cancel(move |_, _, cx| close(cx))
            .on_confirm({
                let view = cx.weak_entity();
                move |_, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if let Some(go) = this.away.take() {
                            this.open(None, cx);
                            cx.defer(go);
                        } else if let Some(to) = this.leaving {
                            this.go(to, cx);
                        }
                    });
                }
            });
        [delete, leave]
    }
}

impl Render for Definitions {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.theme = Theme::installed(cx).clone();
        self.follow_file(window, cx);
        let refused = self.refusal.as_ref().filter(|it| it.at == self.open);
        let between = match (refused, &self.files) {
            (Some(refusal), _) => {
                let title = if refusal.deleted {
                    strings::DELETED_NOT_CAUGHT_UP
                } else {
                    strings::NOT_DELETED
                };
                Some(self.problem_list(title, &refusal.problems))
            }
            (None, Some(files)) if !files.problems.is_empty() => {
                Some(self.problem_list(strings::FILES_DO_NOT_FIT, &files.problems))
            }
            _ => None,
        };
        // Files already read stay on screen through a failed refresh.
        let refresh = self
            .error
            .as_ref()
            .filter(|_| self.files.is_some())
            .map(|error| {
                let problem = Problem {
                    message: error.clone(),
                    line: None,
                };
                self.problem_list(strings::COULD_NOT_READ_FILES, &[problem])
            });
        let body = if self.files.is_none() {
            match &self.error {
                Some(error) => {
                    self.status_line(format!("{}. {error}", strings::COULD_NOT_READ_FILES))
                }
                None => self.status_line(strings::LOADING_FILES),
            }
        } else if self.open.is_some() {
            self.file_view(cx)
        } else {
            self.file_list(cx)
        };
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let keys = &event.keystroke;
                if keys.key == "s" && keys.modifiers.secondary(cx) {
                    cx.stop_propagation();
                    this.save(cx);
                }
            }))
            .children(refresh)
            .children(between)
            .child(body)
            .children(self.dialogs(cx))
    }
}

/// The sentence over the files, with the directory set as code.
fn intro_text(directory: &str, theme: &Theme) -> StyledText {
    let (before, after) = strings::EVERY_FILE_IN
        .split_once("{directory}")
        .unwrap_or((strings::EVERY_FILE_IN, ""));
    let run = |text: &str, family: &str, color| {
        let mut run = TextStyle::default().to_run(text.len());
        run.font = font(family.to_owned());
        run.color = color;
        run
    };
    let plain = &theme.typography.interface_font_family;
    let code = &theme.typography.code_font_family;
    StyledText::new(format!("{before}{directory}{after}")).with_runs(vec![
        run(before, plain, theme.colors.muted_foreground),
        run(directory, code, theme.colors.foreground),
        run(after, plain, theme.colors.muted_foreground),
    ])
}
