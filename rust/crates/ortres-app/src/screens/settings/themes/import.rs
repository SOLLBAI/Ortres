//! The "Add a theme" dialog: `ThemeImportDialog.tsx`.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::TextareaState;
use gpui_kit::*;

use super::definition::{Collection, Definition};
use super::library::{Change, Library};
use super::vscode::{file_stem, first_chars, humanize, pair, parse_import, tell_apart};
use super::{ThemesScreen, strings as copy};
use crate::screens::settings::connected::Notice;
use crate::theme::{Appearance, Theme};
use crate::ui::input::textarea_state;
use crate::ui::{Alert, AlertVariant, Button, ButtonSize, ButtonVariant, Dialog, TextareaField};

/// A larger file is not read: showing it would hold the window up.
const MOST_BYTES: u64 = 256 * 1024;
const LONGEST_NAME: usize = 48;

pub struct Import {
    json: Entity<TextareaState>,
    file_name: Option<String>,
    error: Option<String>,
    is_reading: bool,
    /// Themes of the files whose ids are installed already.
    conflicts: Vec<Definition>,
}

struct File {
    name: String,
    text: Result<String, String>,
}

/// What a set of files adds, before anything is saved.
#[derive(Debug, Default, PartialEq)]
struct Batch {
    installed: Vec<Definition>,
    conflicts: Vec<Definition>,
    failures: Vec<String>,
}

fn size_error(bytes: u64) -> Option<String> {
    let size = |bytes: u64| {
        let kilobytes = bytes as f64 / 1024.;
        if kilobytes < 1024. {
            format!("{} KB", kilobytes.round())
        } else {
            format!("{:.1} MB", kilobytes / 1024.)
        }
    };
    (bytes > MOST_BYTES).then(|| copy::too_large(&size(bytes), &size(MOST_BYTES)))
}

fn read_file(path: &PathBuf) -> File {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let too_large = std::fs::metadata(path)
        .ok()
        .and_then(|data| size_error(data.len()));
    let text = match too_large {
        Some(error) => Err(error),
        None => std::fs::read_to_string(path).map_err(|_| copy::READ_FAILED.to_owned()),
    };
    File { name, text }
}

fn batch(files: Vec<File>, library: &Library) -> Batch {
    let mut result = Batch::default();
    let mut parsed = Vec::new();
    for file in files {
        match file.text.and_then(|text| parse_import(&text)) {
            Ok(theme) => parsed.push((theme, file.name)),
            Err(error) => result.failures.push(format!("{}: {error}", file.name)),
        }
    }
    for theme in pair(tell_apart(parsed)) {
        let is_second = result.installed.iter().any(|other| other.id == theme.id);
        if library.is_installed(&theme.id) {
            result.conflicts.push(theme);
        } else if is_second {
            let error = copy::already_installed(&theme.label);
            result.failures.push(format!("{}: {error}", theme.label));
        } else {
            result.installed.push(theme);
        }
    }
    result
}

/// `versionedCopy`: a name nobody uses yet, the one of the file first.
fn copy_of(
    theme: &Definition,
    preferred: Option<&str>,
    is_taken: impl Fn(&str) -> bool,
) -> Result<Definition, String> {
    if let Some(name) = preferred
        && !name.is_empty()
        && name.to_lowercase() != theme.label.to_lowercase()
        && let Ok(renamed) = theme.renamed(&first_chars(name, LONGEST_NAME))
        && !is_taken(&renamed.id)
    {
        return Ok(renamed);
    }
    for number in 1..100 {
        let suffix = format!(" ({number})");
        let label = first_chars(&theme.label, LONGEST_NAME - suffix.len());
        let renamed = theme.renamed(&format!("{label}{suffix}"))?;
        if !is_taken(&renamed.id) {
            return Ok(renamed);
        }
    }
    Err(copy::too_many_copies(&theme.label))
}

/// The themes saved for `conflicts`: in place of the installed ones, or next to them.
fn resolve(
    conflicts: &[Definition],
    file_name: Option<&str>,
    is_update: bool,
    library: &Library,
) -> (Vec<Definition>, Vec<String>) {
    let mut resolved: Vec<Definition> = Vec::new();
    let mut failures = Vec::new();
    let preferred = file_name
        .filter(|_| conflicts.len() == 1)
        .map(|name| humanize(file_stem(name)));
    for theme in conflicts {
        if is_update {
            let installed = library.custom.iter().find(|old| old.id == theme.id);
            let kept: Option<Collection> = installed.and_then(|old| old.collection.clone());
            let mut theme = theme.clone();
            theme.collection = kept.or(theme.collection);
            resolved.push(theme);
            continue;
        }
        let is_taken =
            |id: &str| library.is_installed(id) || resolved.iter().any(|other| other.id == id);
        match copy_of(theme, preferred.as_deref(), is_taken) {
            Ok(theme) => resolved.push(theme),
            Err(error) => failures.push(format!("{}: {error}", theme.label)),
        }
    }
    (resolved, failures)
}

fn labels(themes: &[Definition]) -> Vec<&str> {
    themes.iter().map(|theme| theme.label.as_str()).collect()
}

impl ThemesScreen {
    pub(super) fn open_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.import = Some(Import {
            json: textarea_state(window, cx, copy::JSON_EXAMPLE),
            file_name: None,
            error: None,
            is_reading: false,
            conflicts: Vec::new(),
        });
        cx.notify();
    }

    fn import_error(&mut self, error: impl Into<String>, cx: &mut Context<Self>) {
        if let Some(import) = &mut self.import {
            import.error = Some(error.into());
        }
        cx.notify();
    }

    fn choose_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = chosen.await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(Ok(Some(paths))) => this.read_files(paths, window, cx),
                Ok(Err(error)) => this.import_error(error.to_string(), cx),
                _ => {}
            });
        })
        .detach();
    }

    fn read_files(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(import) = self.import.as_mut().filter(|_| !paths.is_empty()) else {
            return;
        };
        import.is_reading = true;
        cx.notify();
        let reading = cx
            .background_executor()
            .spawn(async move { paths.iter().map(read_file).collect::<Vec<_>>() });
        cx.spawn_in(window, async move |this, cx| {
            let files = reading.await;
            let _ = this.update_in(cx, |this, window, cx| this.take_files(files, window, cx));
        })
        .detach();
    }

    /// One file is shown to be checked first; several are added at once.
    fn take_files(&mut self, mut files: Vec<File>, window: &mut Window, cx: &mut Context<Self>) {
        let library = self.library(cx);
        let Some(import) = &mut self.import else {
            return;
        };
        import.is_reading = false;
        cx.notify();
        if files.len() == 1
            && let Some(file) = files.pop()
        {
            match file.text {
                Ok(text) => {
                    import.file_name = Some(file.name);
                    import.error = None;
                    import
                        .json
                        .update(cx, |state, cx| state.set_value(text, window, cx));
                }
                Err(error) => import.error = Some(error),
            }
            return;
        }
        let batch = batch(files, &library);
        import.error = (!batch.failures.is_empty()).then(|| batch.failures.join("; "));
        import.conflicts = batch.conflicts;
        let is_done = import.error.is_none() && import.conflicts.is_empty();
        if !batch.installed.is_empty() {
            let change = library.install(&batch.installed);
            let labels = labels(&batch.installed);
            self.add(
                &[change],
                &copy::added(&labels),
                &labels.join(", "),
                is_done,
                cx,
            );
        }
    }

    /// Saves and says so; the dialog stays open while it still has something to tell.
    fn add(
        &mut self,
        changes: &[Change],
        title: &str,
        detail: &str,
        is_done: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.save(changes, copy::SAVE_FAILED, cx) {
            let error = self.notice.take().map(|notice| notice.detail.to_string());
            self.import_error(error.unwrap_or_default(), cx);
            return;
        }
        self.notice = Some(Notice::success(title.to_owned(), detail.to_owned()));
        if is_done {
            self.import = None;
        }
        cx.notify();
    }

    fn submit_json(&mut self, cx: &mut Context<Self>) {
        let Some(import) = &self.import else {
            return;
        };
        let json = import.json.read(cx).value().to_string();
        let parsed = match size_error(json.len() as u64) {
            Some(error) => Err(error),
            None => parse_import(&json),
        };
        let theme = match parsed {
            Ok(theme) => theme,
            Err(error) => return self.import_error(error, cx),
        };
        let library = self.library(cx);
        if library.is_installed(&theme.id) {
            if let Some(import) = &mut self.import {
                import.error = None;
                import.conflicts = vec![theme];
            }
            cx.notify();
            return;
        }
        let mut changes = library.choose_card(&theme);
        changes.push(library.install(std::slice::from_ref(&theme)));
        let detail = match theme.single() {
            Some(Appearance::Light) => copy::NOW_LIGHT,
            Some(Appearance::Dark) => copy::NOW_DARK,
            None => copy::NOW_ACTIVE,
        };
        self.add(&changes, &copy::added(&[&theme.label]), detail, true, cx);
    }

    fn resolve_conflicts(&mut self, is_update: bool, cx: &mut Context<Self>) {
        let library = self.library(cx);
        let Some(import) = &mut self.import else {
            return;
        };
        let conflicts = std::mem::take(&mut import.conflicts);
        let (resolved, failures) =
            resolve(&conflicts, import.file_name.as_deref(), is_update, &library);
        let errors: Vec<String> = import.error.take().into_iter().chain(failures).collect();
        import.error = (!errors.is_empty()).then(|| errors.join("; "));
        let is_done = import.error.is_none();
        if resolved.is_empty() {
            cx.notify();
            return;
        }
        let labels = labels(&resolved);
        let title = if is_update {
            copy::updated(&labels)
        } else {
            copy::added(&labels)
        };
        let change = library.install(&resolved);
        self.add(&[change], &title, &labels.join(", "), is_done, cx);
    }

    fn conflict_card(
        &self,
        conflicts: &[Definition],
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .rounded(theme.sizes.radius_xl)
                    .border_1()
                    .border_color(theme.colors.border.opacity(0.7))
                    .bg(theme.colors.muted.opacity(0.2))
                    .p_3()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(copy::ALREADY_INSTALLED),
                    )
                    .child(
                        div()
                            .mt_1()
                            .text_xs()
                            .text_color(theme.colors.muted_foreground)
                            .child(labels(conflicts).join(", ")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("import-update")
                            .label(copy::UPDATE_EXISTING)
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.resolve_conflicts(true, cx);
                            })),
                    )
                    .child(
                        Button::new("import-both")
                            .label(copy::KEEP_BOTH)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.resolve_conflicts(false, cx);
                            })),
                    )
                    .child(
                        Button::new("import-back")
                            .label(copy::BACK)
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                if let Some(import) = &mut this.import {
                                    import.conflicts.clear();
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("import-cancel")
                            .label(copy::CANCEL)
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.close_dialogs(cx);
                            })),
                    ),
            )
    }

    fn file_card(&self, import: &Import, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let ring = theme.colors.ring;
        let over = theme.colors.accent.opacity(0.2);
        let is_empty = import.json.read(cx).value().trim().is_empty();
        let drop_zone = div()
            .id("import-drop")
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .rounded(theme.sizes.radius_xl)
            .border_1()
            .border_dashed()
            .border_color(theme.colors.border.opacity(0.8))
            .bg(theme.colors.muted.opacity(0.2))
            .p_3()
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.border_color(ring).bg(over))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.read_files(paths.paths().to_vec(), window, cx);
            }))
            .child(
                div()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(copy::THEME_FILE),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(theme.colors.muted_foreground)
                            .child(match &import.file_name {
                                Some(name) => name.clone(),
                                None => copy::DROP_FILES.to_owned(),
                            }),
                    ),
            )
            .child(
                Button::new("import-choose")
                    .icon(IconName::Download)
                    .label(if import.is_reading {
                        copy::READING
                    } else {
                        copy::CHOOSE_FILES
                    })
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .disabled(import.is_reading)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.choose_files(window, cx);
                    })),
            );
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(drop_zone)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(copy::THEME_JSON),
                    )
                    .child(
                        TextareaField::new("import-json", import.json.clone())
                            .height(px(176.))
                            .aria_label(copy::THEME_JSON),
                    ),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("import-cancel")
                            .label(copy::CANCEL)
                            .variant(ButtonVariant::Ghost)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.close_dialogs(cx);
                            })),
                    )
                    .child(
                        Button::new("import-add")
                            .icon(IconName::Plus)
                            .label(copy::ADD_THEME)
                            .disabled(is_empty || import.is_reading)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.submit_json(cx);
                            })),
                    ),
            )
    }

    pub(super) fn import_dialog(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let import = self.import.as_ref()?;
        let body = if import.conflicts.is_empty() {
            self.file_card(import, theme, cx)
        } else {
            self.conflict_card(&import.conflicts, theme, cx)
        };
        let error = import.error.clone().map(|error| {
            Alert::new("import-error")
                .variant(AlertVariant::Error)
                .title(error)
        });
        Some(
            Dialog::new("import-theme")
                .open(true)
                .title(copy::ADD_A_THEME)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .px_6()
                        .pb_6()
                        .child(body)
                        .children(error),
                )
                .on_open_change(cx.processor(|this, _: bool, _, cx| {
                    this.close_dialogs(cx);
                }))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use core::prelude::v1::test;
    use serde_json::json;

    use super::super::definition::built_in;
    use super::*;

    fn library(themes: &[Definition]) -> Library {
        let empty = Library::new(json!({}), None, Appearance::Light);
        let (key, value) = empty.install(themes);
        Library::new(json!({ key: value }), None, Appearance::Light)
    }

    fn named(name: &str) -> Definition {
        built_in()[0].renamed(name).unwrap()
    }

    fn file(name: &str, theme: &Definition) -> File {
        File {
            name: name.to_owned(),
            text: Ok(theme.to_file().to_string()),
        }
    }

    #[test]
    fn several_files_are_sorted_into_new_known_and_broken() {
        let known = named("Known");
        let broken = File {
            name: "broken.json".to_owned(),
            text: Ok("{".to_owned()),
        };
        let files = vec![
            file("a.json", &known),
            file("b.json", &named("New")),
            broken,
        ];
        let batch = batch(files, &library(std::slice::from_ref(&known)));
        assert_eq!(labels(&batch.installed), ["New"]);
        assert_eq!(labels(&batch.conflicts), ["Known"]);
        assert_eq!(batch.failures, [format!("broken.json: {}", copy::NOT_JSON)]);
    }

    #[test]
    fn a_copy_takes_the_name_of_its_file_and_then_counts() {
        let known = named("Known");
        let one = std::slice::from_ref(&known);
        let library = library(&[known.clone(), named("Known (1)")]);
        let (copies, _) = resolve(one, Some("night-sky.json"), false, &library);
        assert_eq!(labels(&copies), ["Night Sky"]);
        let (copies, _) = resolve(one, Some("known.json"), false, &library);
        assert_eq!(labels(&copies), ["Known (2)"]);
        let (updated, _) = resolve(one, None, true, &library);
        assert_eq!(updated, [known]);
    }

    #[test]
    fn files_over_the_limit_are_not_read() {
        assert_eq!(size_error(MOST_BYTES), None);
        assert_eq!(
            size_error(3 * 1024 * 1024),
            Some(copy::too_large("3.0 MB", "256 KB"))
        );
    }
}
