//! Settings → Appearance (S6, #4170): the Interface and Typography rows of
//! `AppearanceSettingsPanel.tsx` and `TypographySettings.tsx`, under the themes of the same page.
//! They are preferences of this device. The web's rows that nothing here follows are left out.

pub mod strings;
#[cfg(test)]
mod tests;

use gpui_kit::component::button::Button as KitButton;
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::*;
use serde_json::{Value, json};

use super::connected::{Form, Notice, TextField, reset_button, row_input};
use super::fields::{self, Page, Place, Setting, Stored};
use super::themes;
use crate::live::Live;
use crate::screens::thread::panel::details::items;
use crate::shell::Shell;
use crate::theme::{MAX_CONTRAST, MIN_CONTRAST, Theme};
use crate::ui::settings_target;
use crate::ui::{Choice, SettingsRow, SettingsSection, Switch};

use strings as copy;

const CONTRAST: &str = "appearanceContrast";

/// A font: the preferences of its family and size, and its words. The app follows only the
/// size of the prompt, so that one has no family.
struct Font {
    family: Option<&'static str>,
    size: &'static str,
    default_size: u16,
    sizes: (u16, u16),
    title: &'static str,
    description: &'static str,
    reset: &'static str,
    size_label: &'static str,
    placeholder: &'static str,
}

const INTERFACE_FONT: Font = Font {
    family: Some("fontFamilySans"),
    size: "fontSizeInterface",
    default_size: 16,
    sizes: (12, 20),
    title: copy::INTERFACE_FONT,
    description: copy::INTERFACE_FONT_DESCRIPTION,
    reset: copy::RESET_INTERFACE_FONT,
    size_label: copy::INTERFACE_FONT_SIZE,
    placeholder: copy::SYSTEM_DEFAULT,
};

const PROMPT_FONT: Font = Font {
    family: None,
    size: "fontSizePrompt",
    default_size: 14,
    sizes: (12, 20),
    title: copy::PROMPT_FONT,
    description: copy::PROMPT_FONT_DESCRIPTION,
    reset: copy::RESET_PROMPT_FONT,
    size_label: copy::PROMPT_FONT_SIZE,
    placeholder: copy::SYSTEM_DEFAULT,
};

const CODE_FONT: Font = Font {
    family: Some("fontFamilyCode"),
    size: "fontSizeCode",
    default_size: 13,
    sizes: (10, 18),
    title: copy::CODE_FONT,
    description: copy::CODE_FONT_DESCRIPTION,
    reset: copy::RESET_CODE_FONT,
    size_label: copy::CODE_FONT_SIZE,
    placeholder: copy::SYSTEM_MONOSPACE,
};

const TERMINAL_FONT: Font = Font {
    family: Some("fontFamilyTerminal"),
    size: "fontSizeTerminal",
    default_size: 12,
    sizes: (8, 20),
    title: copy::TERMINAL_FONT,
    description: copy::TERMINAL_FONT_DESCRIPTION,
    reset: copy::RESET_TERMINAL_FONT,
    size_label: copy::TERMINAL_FONT_SIZE,
    placeholder: copy::SYSTEM_MONOSPACE,
};

/// The code font as the one monospace font, while fonts are not set separately.
const MONOSPACE_FONT: Font = Font {
    title: copy::MONOSPACE_FONT,
    description: copy::MONOSPACE_FONT_DESCRIPTION,
    reset: copy::RESET_MONOSPACE_FONT,
    ..CODE_FONT
};

pub struct AppearanceScreen {
    recorded: Option<Stored>,
    form: Form,
    notice: Option<Notice>,
    contrast: Option<(Entity<SliderState>, Subscription)>,
    is_advanced_open: bool,
    is_interface_open: bool,
    _live: Subscription,
}

impl Page for AppearanceScreen {
    fn form(&mut self) -> &mut Form {
        &mut self.form
    }
    fn tell(&mut self, notice: Notice) {
        self.notice = Some(notice);
    }
}

fn setting(
    key: &'static str,
    title: &'static str,
    description: &'static str,
    default: Value,
    reset: &'static str,
) -> Setting {
    Setting {
        key,
        title,
        description: description.into(),
        place: Place::Device,
        default,
        reset: Some(reset),
    }
}

fn size_of(stored: &Stored, font: &Font) -> u64 {
    let size = stored.device[font.size].as_u64();
    size.unwrap_or(u64::from(font.default_size))
}

/// The font rows of the Typography section.
fn font_rows(stored: &Stored) -> &'static [&'static Font] {
    if stored.device[themes::SEPARATE_FONTS] == true {
        &[&INTERFACE_FONT, &PROMPT_FONT, &CODE_FONT, &TERMINAL_FONT]
    } else {
        &[&INTERFACE_FONT, &MONOSPACE_FONT]
    }
}

fn family_of(stored: &Stored, key: &str) -> String {
    stored.device[key].as_str().unwrap_or_default().to_owned()
}

impl AppearanceScreen {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            recorded: None,
            form: Form::default(),
            notice: None,
            contrast: None,
            is_advanced_open: false,
            is_interface_open: false,
            _live: cx.observe_global::<Live>(|_, cx| cx.notify()),
        }
    }

    pub fn recorded(cx: &mut Context<Self>) -> Self {
        Self {
            recorded: Some(Stored {
                device: serde_json::from_str(include_str!("fixture.json")).unwrap_or_default(),
                config: None,
                can_write: true,
            }),
            ..Self::new(cx)
        }
    }

    fn contrast_row(
        &mut self,
        stored: &Stored,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        let setting = setting(
            CONTRAST,
            copy::CONTRAST,
            copy::CONTRAST_DESCRIPTION,
            json!(100),
            copy::RESET_CONTRAST,
        );
        let value = stored.value(&setting).as_u64().unwrap_or(100);
        let position = value as f32;
        let state = match &self.contrast {
            Some((state, _)) => state.clone(),
            None => {
                let state = cx.new(|_| {
                    SliderState::new()
                        .min(f32::from(MIN_CONTRAST))
                        .max(f32::from(MAX_CONTRAST))
                        .step(5.)
                        .default_value(position)
                });
                let changed = cx.subscribe(&state, move |this, _, event: &SliderEvent, cx| {
                    let SliderEvent::Change(next) = event else {
                        return;
                    };
                    let next = next.start().round() as u64;
                    let stored = this.stored(cx);
                    if stored.device[CONTRAST].as_u64().unwrap_or(100) != next {
                        fields::save(this, Place::Device, CONTRAST, json!(next), cx);
                    }
                });
                self.contrast = Some((state.clone(), changed));
                state
            }
        };
        if state.read(cx).value().start() != position {
            state.update(cx, |state, cx| state.set_value(position, window, cx));
        }
        let shown = div()
            .min_w_12()
            .px_2()
            .py_1()
            .flex()
            .justify_center()
            .rounded(theme.sizes.radius_md)
            .bg(theme.colors.muted)
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .child(format!("{value}%"));
        let slider = Slider::new(&state).accessibility_label(copy::CONTRAST);
        fields::row(&setting, stored, cx).control(
            div()
                .w(rems(13.))
                .flex()
                .items_center()
                .gap_3()
                .child(shown)
                .child(div().flex_1().min_w_0().child(slider)),
        )
    }

    fn font_row(
        &mut self,
        font: &'static Font,
        stored: &Stored,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        let size = size_of(stored, font);
        let screen = cx.weak_entity();
        let sizes = Choice::new(font.size, size.to_string())
            .options(
                (font.sizes.0..=font.sizes.1)
                    .map(|size| (size.to_string(), format!("{size} px")))
                    .collect::<Vec<_>>(),
            )
            .aria_label(font.size_label)
            .on_pick(move |value, _, cx| {
                if let Ok(size) = value.parse::<u16>() {
                    let _ = screen.update(cx, |this, cx| {
                        fields::save(this, Place::Device, font.size, json!(size), cx);
                    });
                }
            });
        let mut control = div().flex().items_center().gap_2();
        let mut is_changed = size != u64::from(font.default_size);
        if let Some(key) = font.family {
            let family = family_of(stored, key);
            is_changed |= !family.is_empty();
            let field = TextField::new(family, font.placeholder);
            let state = self
                .form
                .text(key, field, window, cx, move |this, typed, _, cx| {
                    fields::save(this, Place::Device, key, json!(typed.trim()), cx);
                });
            let label = copy::FONT_FAMILY.replace("{title}", font.title);
            control = control.child(row_input(key, state, label, false));
        }
        let row = SettingsRow::new(font.size, font.title)
            .description(SharedString::from(font.description));
        let row = row.control(control.child(sizes));
        if !is_changed {
            return row;
        }
        row.reset_action(reset_button(
            format!("reset-{}", font.size),
            font.reset,
            cx.listener(move |this, _: &ClickEvent, _, cx| this.reset_font(font, cx)),
        ))
    }

    fn reset_font(&mut self, font: &Font, cx: &mut Context<Self>) {
        if let Some(key) = font.family {
            self.form.forget(key);
            fields::save(self, Place::Device, key, json!(""), cx);
        }
        let size = json!(font.default_size);
        fields::save(self, Place::Device, font.size, size, cx);
    }

    fn set_separate_fonts(&mut self, next: bool, cx: &mut Context<Self>) {
        let value = json!(next);
        fields::save(self, Place::Device, themes::SEPARATE_FONTS, value, cx);
    }

    fn reset_thread_details(&mut self, cx: &mut Context<Self>) {
        let off = json!(false);
        let usage = "threadDetailsUsageEnabled";
        fields::save(self, Place::Device, "threadDetailsItems", json!({}), cx);
        fields::save(self, Place::Device, usage, off, cx);
    }

    fn stored(&self, cx: &App) -> Stored {
        self.recorded.clone().unwrap_or_else(|| Stored::read(cx))
    }

    fn typography(
        &mut self,
        stored: &Stored,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let monospace = setting(
            "fontMonospace",
            copy::USE_MONOSPACE_FONT,
            copy::USE_MONOSPACE_FONT_DESCRIPTION,
            json!(false),
            copy::RESET_USE_MONOSPACE_FONT,
        );
        let wrap = setting(
            "wordWrap",
            copy::WORD_WRAP,
            copy::WORD_WRAP_DESCRIPTION,
            json!(true),
            copy::RESET_WORD_WRAP,
        );
        let mut section = SettingsSection::new("appearance-typography", copy::TYPOGRAPHY)
            .child(fields::switch(&monospace, stored, cx));
        for &font in font_rows(stored) {
            section = section.child(self.font_row(font, stored, window, cx));
        }
        let separate = Switch::new("appearance-separate-fonts")
            .checked(stored.device[themes::SEPARATE_FONTS] == true)
            .aria_label(copy::SEPARATE_FONTS)
            .on_change(cx.listener(|this, next: &bool, _, cx| {
                this.set_separate_fonts(*next, cx);
            }));
        let separate = SettingsRow::new("appearance-separate-fonts-row", copy::SEPARATE_FONTS)
            .description(copy::SEPARATE_FONTS_DESCRIPTION)
            .control(separate);
        let rows = if self.is_advanced_open {
            vec![separate.into_any_element()]
        } else {
            Vec::new()
        };
        section
            .child(fields::switch(&wrap, stored, cx))
            .child(fields::advanced(
                "appearance-advanced-typography",
                rows,
                self.is_advanced_open,
                cx,
                |this| this.is_advanced_open = !this.is_advanced_open,
            ))
    }
}

fn chat_width_row(stored: &Stored, cx: &mut Context<AppearanceScreen>) -> SettingsRow {
    let setting = setting(
        "chatWidth",
        copy::CHAT_WIDTH,
        copy::CHAT_WIDTH_DESCRIPTION,
        json!("comfortable"),
        copy::RESET_CHAT_WIDTH,
    );
    let options = [
        ("comfortable", copy::COMFORTABLE_DEFAULT.into()),
        ("wide", copy::WIDE.into()),
        ("full", copy::FULL.into()),
    ];
    fields::choice(&setting, &options, stored, cx)
}

fn effort_row(stored: &Stored, cx: &mut Context<AppearanceScreen>) -> SettingsRow {
    let setting = setting(
        "effortDisplay",
        copy::EFFORT_DISPLAY,
        copy::EFFORT_DISPLAY_DESCRIPTION,
        json!("label"),
        copy::RESET_EFFORT_DISPLAY,
    );
    let options = [
        ("label", copy::WORD_DEFAULT.into()),
        ("bars", copy::BARS.into()),
    ];
    fields::choice(&setting, &options, stored, cx)
}

/// `ThreadDetailsItemsRow`: the menu of the card itself, reached from Settings.
fn thread_details_row(stored: &Stored, cx: &mut Context<AppearanceScreen>) -> SettingsRow {
    let shown = items::ITEMS
        .iter()
        .filter(|(item, _, _)| items::is_shown(*item, &stored.device));
    let label = copy::THREAD_DETAILS_ON
        .replace("{enabled}", &shown.count().to_string())
        .replace("{total}", &items::ITEMS.len().to_string());
    let menu = KitButton::new("appearance-thread-details")
        .outline()
        .small()
        .label(label)
        .dropdown_caret(true)
        .disabled(stored.is_locked(Place::Device))
        .dropdown_menu(|menu, _, cx| items::menu(menu, cx));
    let row = SettingsRow::new("thread-details-items", copy::THREAD_DETAILS)
        .description(copy::THREAD_DETAILS_DESCRIPTION)
        .control(menu);
    if items::is_default(&stored.device) || stored.is_locked(Place::Device) {
        return row;
    }
    row.reset_action(reset_button(
        "reset-threadDetailsItems".to_owned(),
        copy::RESET_THREAD_DETAILS,
        cx.listener(|this, _: &ClickEvent, _, cx| this.reset_thread_details(cx)),
    ))
}

fn composer_context_row(stored: &Stored, cx: &mut Context<AppearanceScreen>) -> SettingsRow {
    let setting = setting(
        "persistComposerContextStrip",
        copy::COMPOSER_CONTEXT,
        copy::COMPOSER_CONTEXT_DESCRIPTION,
        json!(false),
        copy::RESET_COMPOSER_CONTEXT,
    );
    fields::switch(&setting, stored, cx)
}

impl Render for AppearanceScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut stored = self.stored(cx);
        // These rows exist only with separate fonts on, so a search for one turns them on.
        if settings_target::wants(&["prompt-font", "terminal-font"], cx)
            && stored.device[themes::SEPARATE_FONTS] != true
        {
            match &mut self.recorded {
                Some(recorded) => recorded.device[themes::SEPARATE_FONTS] = json!(true),
                None => self.set_separate_fonts(true, cx),
            }
            stored = self.stored(cx);
        }
        let theme = Theme::installed(cx).clone();
        let contrast = self.contrast_row(&stored, &theme, window, cx);
        let mut page = div().flex().flex_col().gap_8();
        if let Some(notice) = &self.notice {
            page = page.child(notice.alert(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.notice = None;
                cx.notify();
            })));
        }
        let interface = SettingsSection::new("appearance-interface", copy::INTERFACE)
            .child(contrast)
            .child(chat_width_row(&stored, cx))
            .child(thread_details_row(&stored, cx))
            .child(effort_row(&stored, cx));
        let advanced = if self.is_interface_open {
            vec![composer_context_row(&stored, cx).into_any_element()]
        } else {
            Vec::new()
        };
        let interface = interface.child(fields::advanced(
            "appearance-advanced-interface",
            advanced,
            self.is_interface_open,
            cx,
            |this| this.is_interface_open = !this.is_interface_open,
        ));
        page.child(interface)
            .child(self.typography(&stored, window, cx))
    }
}

pub const SCREEN_ID: &str = "S6";
pub const IMPLEMENTED: bool = true;

/// The page is the themes with these rows under them.
pub fn render(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    themes::render(shell, window, cx)
}
