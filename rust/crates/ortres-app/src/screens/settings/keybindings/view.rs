//! The Keybindings page, built from the shared settings controls.

use gpui_kit::assets::IconName as Asset;
use gpui_kit::component::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::searchable_list::SearchableVec;
use gpui_kit::component::select::{Select as KitSelect, SelectEvent, SelectState};
use gpui_kit::component::{Sizable as _, Size};
use gpui_kit::*;
use serde_json::json;

use super::super::connected::{Notice, ServerState};
use super::{
    KeybindingRow, KeybindingSource, KeybindingsModel, OnMutation, REMOVE, Request, Server,
    Shortcut, command_label, command_options, copy, group_for_command, group_keybinding_rows,
    recorded_input, unknown_when_variables,
};
use crate::live::{self, Live};
use crate::theme::Theme;
use crate::ui::{
    ActionMenu, Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, IconButton, InputField,
    InputSize, SelectOption, SettingsPageContainer, SettingsRow, SettingsSection,
    SettingsSectionVariant,
};

/// The web app keeps this choice in the browser, outside its settings.
const LAST_EDITOR: &str = "lastEditor";

/// The searchable list of commands for a new keybinding.
type Commands = Entity<SelectState<SearchableVec<SelectOption>>>;

/// The controls of the row being edited.
#[derive(Clone)]
struct Editor {
    when: Entity<InputState>,
    keys: FocusHandle,
}

pub struct KeybindingsScreen {
    theme: Theme,
    model: KeybindingsModel,
    on_mutation: OnMutation,
    search: Option<(Entity<InputState>, Subscription)>,
    editor: Option<(Editor, Subscription)>,
    commands: Option<(Commands, Subscription)>,
    alert: Option<Notice>,
    pub(super) live: Option<Subscription>,
}

impl KeybindingsScreen {
    pub fn new(theme: Theme, model: KeybindingsModel, on_mutation: OnMutation) -> Self {
        Self {
            theme,
            model,
            on_mutation,
            search: None,
            editor: None,
            commands: None,
            alert: None,
            live: None,
        }
    }

    pub(super) fn follow(&mut self, cx: &mut Context<Self>) {
        if self.model.follow(Server::read(cx)) {
            cx.notify();
        }
    }

    pub fn model(&self) -> &KeybindingsModel {
        &self.model
    }

    fn search_input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some((input, _)) = &self.search {
            return input.clone();
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(copy::SEARCH_KEYBINDINGS)
                .default_value(self.model.query.clone())
        });
        let subscription = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let query = input.read(cx).value().to_string();
                this.model.set_query(&query);
                cx.notify();
            }
        });
        self.search = Some((input.clone(), subscription));
        input
    }

    /// Makes the controls for the row or new row the model has just opened.
    fn open_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let when = self.model.when_draft.clone();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(copy::ALWAYS)
                .default_value(when)
        });
        let subscription = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.model.when_draft = input.read(cx).value().to_string();
                this.model.notice = None;
                cx.notify();
            }
        });
        let keys = cx.focus_handle();
        keys.focus(window, cx);
        self.editor = Some((Editor { when: input, keys }, subscription));
    }

    fn close_editor(&mut self) {
        self.model.close_editor();
        self.editor = None;
        self.commands = None;
    }

    fn send(&mut self, request: Option<Request>, cx: &mut Context<Self>) {
        let Some(request) = request else {
            return;
        };
        self.alert = None;
        (self.on_mutation)(&[(request.method, request.input.clone())]);
        if self.live.is_none() {
            return;
        }
        let title = if request.method == REMOVE {
            copy::UNABLE_TO_REMOVE
        } else {
            copy::UNABLE_TO_SAVE
        };
        live::call(
            cx,
            request.method,
            request.input,
            move |this, answer, cx| {
                this.model.answered(answer.as_ref().map_err(|_| ()));
                match answer {
                    Ok(_) if this.model.editing.is_none() && !this.model.new_row_open => {
                        this.editor = None;
                        this.commands = None;
                    }
                    Ok(_) => {}
                    Err(error) => this.alert = Some(Notice::error(title, error)),
                }
                cx.notify();
            },
        );
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let request = self.model.save_editor();
        self.send(request, cx);
    }

    /// Opens `keybindings.json` in the editor used last, else the first one the server found.
    fn open_file(&mut self, cx: &mut Context<Self>) {
        let server = self.model.server();
        let Some(path) = server.config_path.clone().filter(|_| server.can_open) else {
            return;
        };
        let last = Live::get(cx)
            .and_then(|live| live.preferences().values()[LAST_EDITOR].as_str())
            .map(str::to_owned);
        let editor = last
            .filter(|last| server.editors.contains(last))
            .or_else(|| server.editors.first().cloned());
        let Some(editor) = editor else {
            self.alert = Some(Notice::error(copy::UNABLE_TO_OPEN, copy::NOT_OPENED));
            return;
        };
        let input = json!({ "cwd": path, "editor": editor });
        live::call(cx, "shell.openInEditor", input, |this, answer, cx| {
            if let Err(error) = answer {
                this.alert = Some(Notice::error(copy::UNABLE_TO_OPEN, error));
                cx.notify();
            }
        });
    }

    /// The warning for names in a condition that nothing provides.
    fn unknown_warning(&self, id: String, when: &str) -> Option<IconButton> {
        let unknown = unknown_when_variables(when);
        let label = match unknown.as_slice() {
            [] => return None,
            [one] => copy::UNKNOWN_CONDITION.replace("{condition}", one),
            many => copy::UNKNOWN_CONDITIONS.replace("{conditions}", &many.join(", ")),
        };
        Some(
            IconButton::new(id, IconName::TriangleAlert)
                .label(label.clone())
                .tooltip(format!("{label}. {}", copy::UNKNOWN_DETAIL))
                .variant(ButtonVariant::GhostMuted)
                .size(ButtonSize::Xs),
        )
    }

    fn command_list(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Commands {
        if let Some((state, _)) = &self.commands {
            return state.clone();
        }
        let options: Vec<SelectOption> = command_options(&self.model.rows)
            .into_iter()
            .map(|command| SelectOption::new(command.clone(), command_label(&command)))
            .collect();
        let state = cx.new(|cx| {
            SelectState::new(SearchableVec::new(options), None, window, cx).searchable(true)
        });
        let subscription = cx.subscribe(&state, |this, _, event, cx| {
            let SelectEvent::Confirm(picked): &SelectEvent<SearchableVec<SelectOption>> = event;
            this.model.command_draft = picked.as_ref().map(ToString::to_string);
            this.model.notice = None;
            cx.notify();
        });
        self.commands = Some((state.clone(), subscription));
        state
    }

    fn key_recorder(&self, keys: &FocusHandle, cx: &mut Context<Self>) -> Stateful<Div> {
        let draft = &self.model.key_draft;
        let (text, color) = if draft.is_empty() {
            (
                copy::PRESS_SHORTCUT.to_owned(),
                self.theme.colors.placeholder,
            )
        } else {
            (key_words(draft), self.theme.colors.foreground)
        };
        div()
            .id("keybindings-recorder")
            .track_focus(keys)
            .w(rems(11.0))
            .px_2()
            .py_1()
            .rounded(self.theme.sizes.radius_sm)
            .border_1()
            .border_color(self.theme.colors.border)
            .text_xs()
            .text_color(color)
            .on_key_down(
                cx.listener(|this, event: &KeyDownEvent, _: &mut Window, cx| {
                    cx.stop_propagation();
                    let key = &event.keystroke;
                    let modifiers = key.modifiers;
                    match recorded_input(
                        modifiers.control,
                        modifiers.alt,
                        modifiers.shift,
                        modifiers.platform,
                        &key.key,
                        cfg!(target_os = "macos"),
                    ) {
                        Some(input) => this.model.record_shortcut(&input),
                        None => this.close_editor(),
                    }
                    cx.notify();
                }),
            )
            .child(text)
    }

    fn warning(&self, id: String, labels: &[String]) -> IconButton {
        let text = conflict_words(labels);
        IconButton::new(id, IconName::TriangleAlert)
            .label(text.clone())
            .tooltip(text)
            .variant(ButtonVariant::GhostMuted)
            .size(ButtonSize::Xs)
    }

    fn when_line(&self, child: impl IntoElement) -> Div {
        div()
            .flex()
            .items_center()
            .gap_1p5()
            .child(
                div()
                    .text_xs()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(copy::WHEN),
            )
            .child(child)
    }

    fn save_controls(&self, cx: &mut Context<Self>) -> [Button; 2] {
        let save = Button::new("keybindings-save")
            .label(if self.model.saving {
                copy::SAVING
            } else {
                copy::SAVE
            })
            .size(ButtonSize::Sm)
            .disabled(!self.model.can_save())
            .on_click(cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                this.save(cx);
                cx.notify();
            }));
        let cancel = Button::new("keybindings-cancel")
            .label(copy::CANCEL)
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Sm)
            .on_click(cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                this.close_editor();
                cx.notify();
            }));
        [save, cancel]
    }

    /// The condition field under an open row, with the reason it cannot be saved.
    fn when_editor(&self, editor: &Editor) -> Div {
        let field = div().w(rems(18.0)).child(
            InputField::new("keybindings-when", editor.when.clone())
                .size(InputSize::Sm)
                .aria_label(copy::WHEN_EXPRESSION),
        );
        let warning = self.unknown_warning("keybindings-unknown".into(), &self.model.when_draft);
        let mut column = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(self.when_line(field).children(warning));
        if let Some(notice) = &self.model.notice {
            column = column.child(
                div()
                    .text_xs()
                    .text_color(self.theme.colors.error)
                    .child(notice.clone()),
            );
        }
        column
    }

    fn menu(&self, row: &KeybindingRow, cx: &mut Context<Self>) -> Option<ActionMenu> {
        let can_reset = row.source == KeybindingSource::Custom && row.default_key.is_some();
        let can_unassign = row.source == KeybindingSource::Default && !row.is_unassigned;
        let can_remove = row.source != KeybindingSource::Default && !row.is_unassigned;
        if !(can_reset || can_unassign || can_remove) {
            return None;
        }
        let mut menu = ActionMenu::new(
            format!("keybindings-menu-{}", row.id),
            copy::ACTIONS_FOR.replace("{command}", &command_label(&row.command)),
        )
        .disabled(!self.model.can_write());
        type Act = fn(&mut KeybindingsModel, &str) -> Option<Request>;
        let actions: [(bool, &'static str, Act); 3] = [
            (
                can_reset,
                copy::RESET_TO_DEFAULT,
                KeybindingsModel::reset_row,
            ),
            (can_unassign, copy::UNASSIGN, KeybindingsModel::unassign_row),
            (can_remove, copy::REMOVE, KeybindingsModel::remove_row),
        ];
        for (shown, label, act) in actions {
            if shown {
                let screen = cx.entity();
                let id = row.id.clone();
                menu = menu.item(label, move |_, cx| {
                    screen.update(cx, |this, cx| {
                        let request = act(&mut this.model, &id);
                        this.send(request, cx);
                        cx.notify();
                    });
                });
            }
        }
        Some(menu)
    }

    fn row(&self, row: &KeybindingRow, cx: &mut Context<Self>) -> SettingsRow {
        let mut settings_row = SettingsRow::new(
            format!("keybindings-row-{}", row.id),
            command_label(&row.command),
        );
        let badge = match row.source {
            KeybindingSource::Default => None,
            KeybindingSource::Custom => Some(copy::CUSTOM),
            KeybindingSource::Project => Some(copy::PROJECT),
        };
        if let Some(words) = badge {
            settings_row = settings_row.title_suffix(
                Badge::new(
                    SharedString::from(format!("keybindings-source-{}", row.id)),
                    words,
                )
                .variant(BadgeVariant::Outline),
            );
        }
        let mut control = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap_1p5();
        let editor = self
            .editor
            .as_ref()
            .filter(|_| self.model.editing.as_deref() == Some(row.id.as_str()));
        if let Some((editor, _)) = editor {
            let conflicts = self.model.editor_conflicts();
            if !conflicts.is_empty() {
                control = control.child(self.warning("keybindings-conflict".into(), &conflicts));
            }
            let [save, cancel] = self.save_controls(cx);
            return settings_row
                .control(
                    control
                        .child(self.key_recorder(&editor.keys, cx))
                        .child(save)
                        .child(cancel),
                )
                .child(self.when_editor(editor));
        }
        if !row.conflicts.is_empty() {
            control = control
                .child(self.warning(format!("keybindings-conflict-{}", row.id), &row.conflicts));
        }
        if let Some(menu) = self.menu(row, cx) {
            control = control.child(menu);
        }
        let keys = if row.is_unassigned || row.key.is_empty() {
            copy::UNASSIGNED.to_owned()
        } else {
            key_words(&row.key)
        };
        let when = if row.when.is_empty() {
            copy::ALWAYS.to_owned()
        } else {
            row.when.clone()
        };
        let edit = |id: String, label: String, aria: String, variant, cx: &mut Context<Self>| {
            let row_id = row.id.clone();
            Button::new(SharedString::from(id))
                .label(label)
                .aria_label(aria)
                .variant(variant)
                .size(ButtonSize::Xs)
                .disabled(!self.model.can_write())
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.model.edit(&row_id);
                    this.open_editor(window, cx);
                    cx.notify();
                }))
        };
        let command = command_label(&row.command);
        let shortcut = edit(
            format!("keybindings-key-{}", row.id),
            keys.clone(),
            copy::EDIT_SHORTCUT_FOR
                .replace("{command}", &command)
                .replace("{shortcut}", &keys),
            ButtonVariant::Secondary,
            cx,
        );
        settings_row = settings_row.control(control.child(shortcut));
        if row.is_unassigned {
            return settings_row.description(copy::NO_SHORTCUT);
        }
        let condition = edit(
            format!("keybindings-condition-{}", row.id),
            when,
            copy::EDIT_WHEN_FOR.replace("{command}", &command),
            ButtonVariant::GhostMuted,
            cx,
        );
        let warning = self.unknown_warning(format!("keybindings-unknown-{}", row.id), &row.when);
        settings_row.child(self.when_line(condition).children(warning))
    }

    fn new_row(
        &mut self,
        editor: &Editor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let commands = self.command_list(window, cx);
        let command = div().w(rems(14.0)).child(
            KitSelect::new(&commands)
                .with_size(Size::Small)
                .placeholder(copy::COMMAND)
                .search_placeholder(copy::SEARCH)
                .empty(|_, _| div().p_2().text_xs().child(copy::NO_RESULTS)),
        );
        let mut control = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(command);
        let conflicts = self.model.editor_conflicts();
        if !conflicts.is_empty() {
            control = control.child(self.warning("keybindings-conflict".into(), &conflicts));
        }
        let [save, cancel] = self.save_controls(cx);
        SettingsSection::new("keybindings-new", copy::NEW_KEYBINDING)
            .variant(SettingsSectionVariant::Plain)
            .hide_title(true)
            .child(
                crate::ui::SettingsGroup::new("keybindings-new-group").child(
                    SettingsRow::new("keybindings-new-row", copy::NEW_KEYBINDING)
                        .control(
                            control
                                .child(self.key_recorder(&editor.keys, cx))
                                .child(save)
                                .child(cancel),
                        )
                        .child(self.when_editor(editor)),
                ),
            )
    }

    fn toolbar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> SettingsSection {
        let input = self.search_input(window, cx);
        let add = Button::new("keybindings-add")
            .label(copy::ADD_KEYBINDING)
            .icon(IconName::Plus)
            .variant(ButtonVariant::Outline)
            .disabled(self.model.new_row_open || !self.model.can_write())
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.model.start_new();
                this.open_editor(window, cx);
                cx.notify();
            }));
        let server = self.model.server();
        let open = IconButton::new("keybindings-open-file", Asset::FileBraces)
            .label(copy::OPEN_FILE)
            .tooltip(copy::OPEN_FILE)
            .variant(ButtonVariant::Outline)
            .disabled(server.config_path.is_none() || !server.can_open)
            .on_click(cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                this.open_file(cx);
                cx.notify();
            }));
        SettingsSection::new("keybindings", copy::KEYBINDINGS).child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .px_4()
                .py_3()
                .child(
                    div().flex_1().min_w(rems(12.0)).child(
                        InputField::new("keybindings-search", input)
                            .size(InputSize::Sm)
                            .aria_label(copy::SEARCH_KEYBINDINGS),
                    ),
                )
                .child(add)
                .child(open),
        )
    }

    fn message(&self, text: &'static str) -> Div {
        div()
            .text_xs()
            .text_color(self.theme.colors.muted_foreground)
            .child(text)
    }
}

/// A stored shortcut as the keys a person presses.
pub(super) fn key_words(key: &str) -> String {
    let mut shortcut = Shortcut::parse(key);
    if shortcut.key.chars().count() == 1 {
        shortcut.key = shortcut.key.to_uppercase();
    }
    shortcut.label(cfg!(target_os = "macos"))
}

fn conflict_words(labels: &[String]) -> String {
    let first = labels
        .iter()
        .take(3)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    let words = match labels.len() {
        1 => copy::CONFLICTS_ONE.replace("{command}", &first),
        2 | 3 => copy::CONFLICTS_WITH.replace("{commands}", &first),
        _ => copy::CONFLICTS_MORE.replace("{commands}", &first),
    };
    format!("{words} {}", copy::MATCHING_WINS)
}

impl Render for KeybindingsScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut page = SettingsPageContainer::new("settings-keybindings-page");
        if let Some(alert) = &self.alert {
            page = page.child(alert.alert(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.alert = None;
                cx.notify();
            })));
        }
        if let Some(notice) = self.model.server().state.notice() {
            page = page.child(notice);
        } else {
            page = page.child(self.toolbar(window, cx));
            if !self.model.server().can_write {
                page = page.child(self.message(copy::READ_ONLY));
            }
            if self.model.new_row_open
                && let Some((editor, _)) = &self.editor
            {
                let editor = editor.clone();
                page = page.child(self.new_row(&editor, window, cx));
            }
            let rows = self.model.filtered_rows();
            for group in group_keybinding_rows(&rows) {
                let mut section = SettingsSection::new(
                    SharedString::from(format!("keybindings-{}", group.id)),
                    group.title,
                );
                for row in rows
                    .iter()
                    .filter(|row| group_for_command(&row.command).id == group.id)
                {
                    section = section.child(self.row(row, cx));
                }
                page = page.child(section);
            }
            if rows.is_empty() {
                page = page.child(self.message(copy::NO_MATCHING));
            }
        }
        div()
            .id("settings-keybindings")
            .size_full()
            .overflow_y_scroll()
            .bg(self.theme.colors.background)
            .text_color(self.theme.colors.foreground)
            .child(page)
    }
}
