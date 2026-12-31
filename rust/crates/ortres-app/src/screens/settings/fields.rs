//! Rows for settings that hold one value: read where they are kept, saved when they change, and
//! put back to their default.

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::*;
use serde_json::{Value, json};

use super::connected::{
    Form, Notice, TextField, holds_scope, ready_config, reset_button, row_input, update_settings,
};
use super::themes;
use crate::data::SETTINGS_WRITE;
use crate::live::{self, Live};
use crate::theme::Theme;
use crate::ui::settings_target;
use crate::ui::{Choice, SettingsRow, Switch};

const ADVANCED: &str = "Advanced";
const NOT_SAVED: &str = "Could not save the settings";

/// Who keeps a setting: this app, or the server for everyone who uses it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Device,
    Server,
}

#[derive(Clone)]
pub struct Setting {
    pub key: &'static str,
    pub title: &'static str,
    pub description: SharedString,
    pub place: Place,
    pub default: Value,
    /// The name of the button that puts the default back; some settings have none.
    pub reset: Option<&'static str>,
}

/// The stored settings at one render.
#[derive(Clone, Default)]
pub struct Stored {
    pub device: Value,
    /// The whole configuration; `None` without a connected server.
    pub config: Option<Arc<Value>>,
    pub can_write: bool,
}

impl Stored {
    pub fn read(cx: &App) -> Self {
        Self {
            device: Live::get(cx)
                .map(|live| live.preferences().values().clone())
                .unwrap_or_default(),
            config: ready_config(cx),
            can_write: holds_scope(SETTINGS_WRITE, cx),
        }
    }

    pub fn value(&self, setting: &Setting) -> Value {
        let settings = match setting.place {
            Place::Device => &self.device,
            Place::Server => match &self.config {
                Some(config) => &config["settings"],
                None => &Value::Null,
            },
        };
        match settings.get(setting.key) {
            Some(value) => value.clone(),
            None => setting.default.clone(),
        }
    }

    pub fn is_locked(&self, place: Place) -> bool {
        place == Place::Server && (self.config.is_none() || !self.can_write)
    }
}

/// A page that shows such rows.
pub trait Page: Sized + 'static {
    fn form(&mut self) -> &mut Form;
    /// Tells the person that a change was not kept.
    fn tell(&mut self, notice: Notice);
}

pub fn save<P: Page>(
    page: &mut P,
    place: Place,
    key: &'static str,
    value: Value,
    cx: &mut Context<P>,
) {
    match place {
        Place::Device => {
            if let Err(error) = live::save_preferences(cx, &[(key, value)]) {
                page.tell(Notice::error(NOT_SAVED, error));
            }
            // Theme, fonts and diff colors are among these.
            themes::apply(cx);
            cx.notify();
        }
        Place::Server => save_patch(json!({ key: value }), key, cx),
    }
}

/// Changes several server settings at once. `field` is drawn again if the server refuses.
pub fn save_patch<P: Page>(patch: Value, field: &'static str, cx: &mut Context<P>) {
    update_settings(cx, patch, move |page: &mut P, result, cx| {
        if let Err(error) = result {
            page.form().forget(field);
            page.tell(Notice::error(NOT_SAVED, error));
            cx.notify();
        }
    });
}

/// The row without its control.
pub fn row<P: Page>(setting: &Setting, stored: &Stored, cx: &mut Context<P>) -> SettingsRow {
    let row = SettingsRow::new(setting.key, setting.title).description(setting.description.clone());
    let (place, key, default) = (setting.place, setting.key, setting.default.clone());
    match setting.reset {
        Some(label) if stored.value(setting) != default && !stored.is_locked(place) => row
            .reset_action(reset_button(
                format!("reset-{key}"),
                label,
                cx.listener(move |page, _: &ClickEvent, _, cx| {
                    save(page, place, key, default.clone(), cx);
                }),
            )),
        _ => row,
    }
}

pub fn switch<P: Page>(setting: &Setting, stored: &Stored, cx: &mut Context<P>) -> SettingsRow {
    let (page, place, key) = (cx.weak_entity(), setting.place, setting.key);
    row(setting, stored, cx).control(
        Switch::new(format!("switch-{key}"))
            .checked(stored.value(setting) == true)
            .disabled(stored.is_locked(place))
            .aria_label(setting.title)
            .on_change(move |checked, _, cx| {
                let value = json!(checked);
                let _ = page.update(cx, |page, cx| save(page, place, key, value, cx));
            }),
    )
}

pub fn choice<P: Page>(
    setting: &Setting,
    options: &[(&'static str, SharedString)],
    stored: &Stored,
    cx: &mut Context<P>,
) -> SettingsRow {
    let (page, place, key) = (cx.weak_entity(), setting.place, setting.key);
    let value = stored.value(setting);
    row(setting, stored, cx).control(
        Choice::new(
            format!("choice-{key}"),
            value.as_str().unwrap_or_default().to_owned(),
        )
        .options(options.iter().cloned())
        .disabled(stored.is_locked(place))
        .aria_label(setting.title)
        .on_pick(move |value, _, cx| {
            let value = json!(value.as_ref());
            let _ = page.update(cx, |page, cx| save(page, place, key, value, cx));
        }),
    )
}

pub fn text<P: Page>(
    page: &mut P,
    setting: &Setting,
    placeholder: &'static str,
    stored: &Stored,
    window: &mut Window,
    cx: &mut Context<P>,
) -> SettingsRow {
    let (place, key) = (setting.place, setting.key);
    let value = stored.value(setting);
    let field = TextField::new(value.as_str().unwrap_or_default().to_owned(), placeholder);
    let state = page
        .form()
        .text(key, field, window, cx, move |page, value, _, cx| {
            save(page, place, key, json!(value.trim()), cx);
        });
    let is_locked = stored.is_locked(place);
    row(setting, stored, cx).control(row_input(key, state, setting.title, is_locked))
}

/// The whole number typed into a field, or why it cannot be used.
pub fn whole_number(typed: &str, range: std::ops::RangeInclusive<i64>) -> Result<i64, String> {
    let (least, most) = (*range.start(), *range.end());
    match typed.trim().parse::<i64>() {
        Ok(number) if range.contains(&number) => Ok(number),
        _ => Err(format!("Use a whole number from {least} to {most}.")),
    }
}

/// A row for a whole number. A value outside `range` is told and not sent.
pub fn number<P: Page>(
    page: &mut P,
    setting: &Setting,
    range: std::ops::RangeInclusive<i64>,
    stored: &Stored,
    window: &mut Window,
    cx: &mut Context<P>,
) -> SettingsRow {
    let (place, key, title) = (setting.place, setting.key, setting.title);
    let value = stored.value(setting).as_i64();
    let field = TextField::new(value.map_or(String::new(), |it| it.to_string()), "");
    let state =
        page.form().text(
            key,
            field,
            window,
            cx,
            move |page, typed, _, cx| match whole_number(&typed, range.clone()) {
                Ok(number) => save(page, place, key, json!(number), cx),
                Err(error) => {
                    page.form().forget(key);
                    page.tell(Notice::error(title, error));
                    cx.notify();
                }
            },
        );
    let is_locked = stored.is_locked(place);
    row(setting, stored, cx).control(row_input(key, state, title, is_locked).w(px(96.)))
}

/// A row with a text area under its text.
pub fn area<P: Page>(
    page: &mut P,
    setting: &Setting,
    placeholder: &'static str,
    stored: &Stored,
    window: &mut Window,
    cx: &mut Context<P>,
) -> Div {
    let (place, key) = (setting.place, setting.key);
    let value = stored.value(setting);
    let field = TextField::new(value.as_str().unwrap_or_default().to_owned(), placeholder);
    let state = page
        .form()
        .area(key, field, window, cx, move |page, value, cx| {
            save(page, place, key, json!(value.trim()), cx);
        });
    let is_locked = stored.is_locked(place);
    div().child(row(setting, stored, cx)).child(
        div().max_w(px(672.)).px_4().pb_4().child(
            crate::ui::TextareaField::new(key, state)
                .height(px(96.))
                .disabled(is_locked)
                .aria_label(setting.title),
        ),
    )
}

/// `AdvancedSettings`: rows that stay folded at the end of a section.
pub fn advanced<P: Page>(
    id: &'static str,
    rows: Vec<AnyElement>,
    is_open: bool,
    cx: &mut Context<P>,
    toggle: fn(&mut P),
) -> Div {
    if !is_open && settings_target::opens(id, cx) {
        let page = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = page.update(cx, |page, cx| {
                toggle(page);
                cx.notify();
            });
        });
    }
    let theme = Theme::installed(cx).clone();
    let line = theme.colors.border.opacity(0.5);
    let fold = div()
        .id(id)
        .role(Role::Button)
        .aria_label(ADVANCED)
        .aria_expanded(is_open)
        .tab_index(0)
        .flex()
        .items_center()
        .gap(px(6.))
        .min_h(px(40.))
        .px_4()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.colors.muted_foreground)
        .cursor_pointer()
        .hover(|fold| fold.text_color(theme.colors.foreground))
        .focus_visible(|fold| fold.text_color(theme.colors.foreground))
        .on_click(cx.listener(move |page, _: &ClickEvent, _, cx| {
            toggle(page);
            cx.notify();
        }))
        .child(Icon::new(if is_open {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        }))
        .child(ADVANCED);
    let rows = is_open.then_some(rows).into_iter().flatten();
    div()
        .child(fold)
        .children(rows.map(|row| div().border_t_1().border_color(line).child(row)))
}

/// Says why the server's settings cannot be changed.
pub fn limited_row(stored: &Stored) -> Option<SettingsRow> {
    (stored.config.is_some() && !stored.can_write).then(|| {
        SettingsRow::new("limited", "Limited permissions")
            .description("This session can view these settings but can't change them.")
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    fn setting(place: Place) -> Setting {
        Setting {
            key: "example",
            title: "Example",
            description: "".into(),
            place,
            default: json!(7),
            reset: None,
        }
    }

    #[test]
    fn a_missing_value_reads_as_the_default_and_a_null_does_not() {
        let stored = |settings: Value| Stored {
            device: Value::Null,
            config: Some(Arc::new(json!({ "settings": settings }))),
            can_write: true,
        };
        let setting = setting(Place::Server);
        assert_eq!(stored(json!({})).value(&setting), json!(7));
        assert_eq!(
            stored(json!({ "example": null })).value(&setting),
            Value::Null
        );
        assert_eq!(stored(json!({ "example": 3 })).value(&setting), json!(3));
    }

    #[test]
    fn only_server_settings_need_a_server_and_a_permission() {
        let stored = Stored::default();
        assert!(stored.is_locked(Place::Server) && !stored.is_locked(Place::Device));
    }

    #[test]
    fn a_number_outside_the_range_is_refused() {
        assert_eq!(whole_number(" 14 ", 1..=90), Ok(14));
        assert!(whole_number("0", 1..=90).is_err());
        assert!(whole_number("1.5", 1..=90).is_err());
        assert!(whole_number("", 1..=90).is_err());
    }
}
