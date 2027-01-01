//! Settings → Appearance, themes part (S7, #4171): `ThemeSettings.tsx`, `ThemeEditorPanel.tsx` and
//! `ThemeImportDialog.tsx`. Themes are preferences of this device, so they work without a server;
//! a connected one can publish more.

mod color;
mod definition;
mod draft;
mod editor;
mod import;
mod library;
mod preview;
mod strings;
mod vscode;

use std::path::Path;

use gpui_kit::assets::IconName;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::live::Live;
use crate::screens::settings::appearance::AppearanceScreen;
use crate::screens::settings::connected::Notice;
use crate::shell::Shell;
use crate::theme::{Appearance, DarkStyle, Theme};
use crate::ui::settings_target::mark;
use crate::ui::{
    AlertDialog, Button, ButtonSize, ButtonVariant, IconButton, SettingsPageContainer,
};

pub use editor::{overlay, recorded_editor, toggle as toggle_editor};
pub use library::{Library, SEPARATE_FONTS, apply, save};

use definition::{Colors, Definition, appearance_name, built_in};
use editor::Session;
use import::Import;
use library::{Base, CUSTOM_ID, Change, Mode};
use strings as copy;

/// The themes a person is asked about before they go away.
struct Removal {
    label: String,
    themes: Vec<Definition>,
    selected: Vec<String>,
}

pub struct ThemesScreen {
    focus: FocusHandle,
    /// Shown instead of the preferences, for pictures.
    recorded: Option<Library>,
    notice: Option<Notice>,
    removal: Option<Removal>,
    import: Option<Import>,
    /// The rest of the Appearance page.
    rows: Option<Entity<AppearanceScreen>>,
    _live: Subscription,
}

/// The screen outlives a change of theme, which builds every other view again.
struct Page(Entity<ThemesScreen>);

impl Global for Page {}

/// One palette of a card, with the theme it belongs to.
struct Choice {
    /// `None` is the standard look.
    theme: Option<String>,
    label: String,
    appearance: Appearance,
    colors: Colors,
}

/// A card of the library: one theme, or a collection of variants.
struct Card {
    id: String,
    label: String,
    choices: Vec<Choice>,
    tooltip: &'static str,
    kind: Kind,
}

enum Kind {
    Standard,
    /// Built in, or offered by the connected computer.
    Fixed(Definition),
    Installed(Vec<Definition>),
}

impl ThemesScreen {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            recorded: None,
            notice: None,
            removal: None,
            import: None,
            rows: None,
            _live: cx.observe_global::<Live>(|_, cx| cx.notify()),
        }
    }

    pub fn with_rows(mut self, rows: Entity<AppearanceScreen>) -> Self {
        self.rows = Some(rows);
        self
    }

    pub fn recorded(cx: &mut Context<Self>) -> Self {
        Self {
            recorded: Some(Library::recorded()),
            ..Self::new(cx)
        }
    }

    pub fn with_import(mut self, window: &mut Window, cx: &mut Context<Self>) -> Self {
        self.open_import(window, cx);
        self
    }

    fn library(&self, cx: &App) -> Library {
        self.recorded.clone().unwrap_or_else(|| Library::read(cx))
    }

    fn save(&mut self, changes: &[Change], failure: &'static str, cx: &mut Context<Self>) -> bool {
        self.notice = library::save(changes, cx)
            .err()
            .map(|error| Notice::error(failure, error));
        cx.notify();
        self.notice.is_none()
    }

    fn choose(&mut self, changes: &[Change], cx: &mut Context<Self>) {
        self.save(changes, copy::SAVE_FAILED, cx);
    }

    fn choose_theme(&mut self, id: Option<&str>, cx: &mut Context<Self>) {
        let library = self.library(cx);
        let changes = match id.map(|id| library.find(id)) {
            None => library.choose_standard(),
            Some(Some(theme)) => library.choose_card(theme),
            Some(None) => return,
        };
        self.choose(&changes, cx);
    }

    /// The card of a collection chooses its first light and its first dark variant.
    fn choose_collection(&mut self, themes: &[Definition], cx: &mut Context<Self>) {
        if let [theme] = themes {
            self.choose_theme(Some(&theme.id), cx);
            return;
        }
        for appearance in [Appearance::Light, Appearance::Dark] {
            let first = themes
                .iter()
                .find(|theme| theme.colors_for(appearance).is_some());
            if let Some(theme) = first {
                let changes = self.library(cx).choose_half(appearance, Some(&theme.id));
                self.choose(&changes, cx);
            }
        }
    }

    fn edit(&mut self, session: Session, window: &mut Window, cx: &mut Context<Self>) {
        editor::open(session, &self.library(cx), window, cx);
    }

    fn duplicate(
        &mut self,
        theme: Option<&Definition>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let label = theme.map_or(copy::ORTRES, |theme| &theme.label);
        let session = Session::New {
            seed: theme.cloned(),
            name: format!("{label} copy"),
        };
        self.edit(session, window, cx);
    }

    /// Asks where the file goes and writes it there.
    fn export(&mut self, theme: &Definition, cx: &mut Context<Self>) {
        let name = format!("{}.json", theme.id);
        let text = format!("{:#}\n", theme.to_file());
        let folder = std::env::home_dir().unwrap_or_default();
        let chosen = cx.prompt_for_new_path(Path::new(&folder), Some(&name));
        cx.spawn(async move |this, cx| {
            let result = match chosen.await {
                Ok(Ok(Some(path))) => cx
                    .background_executor()
                    .spawn(async move { std::fs::write(path, text) })
                    .await
                    .map_err(|error| error.to_string()),
                Ok(Err(error)) => Err(error.to_string()),
                _ => Ok(()),
            };
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = result {
                    this.notice = Some(Notice::error(copy::EXPORT_FAILED, error));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn ask_removal(&mut self, label: &str, themes: Vec<Definition>, cx: &mut Context<Self>) {
        let selected = match themes.as_slice() {
            [theme] => vec![theme.id.clone()],
            _ => Vec::new(),
        };
        self.removal = Some(Removal {
            label: label.to_owned(),
            themes,
            selected,
        });
        cx.notify();
    }

    fn remove(&mut self, cx: &mut Context<Self>) {
        let Some(removal) = self.removal.take_if(|it| !it.selected.is_empty()) else {
            return;
        };
        let changes = self.library(cx).remove(&removal.selected);
        self.save(&changes, copy::REMOVE_FAILED, cx);
    }

    fn close_dialogs(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.removal.is_some() || self.import.is_some();
        self.removal = None;
        self.import = None;
        cx.notify();
        open
    }

    fn tile(
        &self,
        id: &'static str,
        name: &'static str,
        picture: Div,
        label: String,
        active: bool,
        theme: &Theme,
    ) -> Stateful<Div> {
        let colors = &theme.colors;
        let hover = colors.accent.opacity(0.1);
        let focus = colors.foreground.opacity(0.6);
        div()
            .id(id)
            .flex()
            .flex_col()
            .gap_1p5()
            .rounded(theme.sizes.radius_xl)
            .cursor_pointer()
            .tab_index(0)
            .focus_visible(move |style| style.border_color(focus))
            .role(Role::Button)
            .aria_label(name)
            .aria_selected(active)
            .map(|it| {
                // The chosen ring is thicker, and the padding gives the pixel back.
                if active {
                    it.border_2()
                        .p(px(7.))
                        .border_color(colors.ring)
                        .bg(colors.accent.opacity(0.3))
                } else {
                    it.border_1()
                        .p_2()
                        .border_color(colors.border.opacity(0.7))
                        .bg(colors.card.opacity(0.6))
                        .hover(move |style| style.bg(hover))
                }
            })
            .child(picture)
            .child(
                div()
                    .text_center()
                    .text_xs()
                    .line_height(px(16.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if active {
                        colors.foreground
                    } else {
                        colors.muted_foreground
                    })
                    .truncate()
                    .child(label),
            )
    }

    fn mode_tiles(&self, library: &Library, theme: &Theme, cx: &mut Context<Self>) -> Div {
        // A theme somebody made owns the whole look, so no standard tile shows as chosen then.
        let custom = library
            .active()
            .is_some_and(|theme| library.is_installed(&theme.id));
        let light = Mode::Only(Appearance::Light);
        let dark = Mode::Only(Appearance::Dark);
        let options = [
            (
                "mode-system",
                copy::SYSTEM,
                copy::FOLLOW_SYSTEM,
                Mode::System,
                None,
            ),
            ("mode-light", copy::LIGHT, copy::USE_LIGHT, light, None),
            ("mode-dark", copy::DARK, copy::USE_DARK, dark, Some("gray")),
            ("mode-oled", copy::OLED, copy::USE_OLED, dark, Some("oled")),
        ];
        let mut tiles: Vec<AnyElement> = Vec::new();
        for (id, label, name, mode, style) in options {
            let used = library.dark_style();
            let shown = match style {
                Some("oled") => DarkStyle::Oled,
                Some(_) => DarkStyle::Gray,
                None => used,
            };
            let panes = match mode {
                Mode::System => vec![
                    tile_colors(library, Appearance::Light, used),
                    tile_colors(library, Appearance::Dark, used),
                ],
                Mode::Only(appearance) => vec![tile_colors(library, appearance, shown)],
            };
            let active = !custom && library.mode() == mode && (style.is_none() || shown == used);
            tiles.push(
                self.tile(
                    id,
                    name,
                    preview::wireframe(&panes, theme),
                    label.to_owned(),
                    active,
                    theme,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let changes = this.library(cx).choose_mode(mode, style);
                    this.choose(&changes, cx);
                }))
                .into_any_element(),
            );
        }
        tiles.push(self.custom_tile(library, theme, cx).into_any_element());
        div()
            .grid()
            .grid_cols(5)
            .gap_3()
            .items_start()
            .children(tiles)
    }

    fn custom_tile(&self, library: &Library, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let own = library.find(CUSTOM_ID);
        let active = library.active().is_some_and(|theme| theme.id == CUSTOM_ID);
        let panes = match own {
            Some(own) => own
                .modes()
                .into_iter()
                .filter_map(|mode| own.colors_for(mode).cloned())
                .collect(),
            None => vec![preview::standard(Appearance::Light, DarkStyle::Gray)],
        };
        let label = own.map_or(copy::CUSTOM, |own| &own.label).to_owned();
        let picture = preview::wireframe(&panes, theme);
        let tile = self
            .tile(
                "mode-custom",
                copy::USE_CUSTOM,
                picture,
                label,
                active,
                theme,
            )
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                let changes = this.library(cx).choose_custom();
                this.choose(&changes, cx);
            }));
        let screen = cx.weak_entity();
        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(tile)
            .when(active, |it| {
                it.child(
                    Button::new("custom-edit")
                        .icon(IconName::PenLine)
                        .label(copy::EDIT)
                        .aria_label(copy::EDIT_CUSTOM)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Xs)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            let own = this.library(cx).find(CUSTOM_ID).cloned();
                            if let Some(own) = own {
                                this.edit(Session::Edit(own), window, cx);
                            }
                        })),
                )
                .child(
                    KitButton::new("custom-reset")
                        .secondary()
                        .outline()
                        .xsmall()
                        .icon(IconName::RotateCcw)
                        .label(copy::SET_AS_DEFAULT)
                        .accessibility_label(copy::RESET_CUSTOM)
                        .dropdown_menu(move |menu, _, _| {
                            [
                                (copy::SYSTEM, Base::System),
                                (copy::LIGHT, Base::Light),
                                (copy::DARK, Base::Dark),
                                (copy::OLED, Base::Oled),
                            ]
                            .into_iter()
                            .fold(menu, |menu, (label, base)| {
                                let screen = screen.clone();
                                menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                                    let _ = screen.update(cx, |this, cx| {
                                        let change = this.library(cx).reset_custom(base);
                                        this.choose(&[change], cx);
                                    });
                                }))
                            })
                        }),
                )
            })
    }

    fn choice(
        &self,
        card: &Card,
        at: usize,
        is_large: bool,
        library: &Library,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let choice = &card.choices[at];
        let appearance = choice.appearance;
        let owner = library.owner(appearance).map(|theme| &theme.id);
        let on = owner == choice.theme.as_ref();
        let icon = match appearance {
            Appearance::Light => IconName::Sun,
            Appearance::Dark => IconName::Moon,
        };
        let is_collection = matches!(&card.kind, Kind::Installed(themes) if themes.len() > 1);
        let mode = appearance_name(appearance);
        let name = if is_collection {
            copy::use_for(&choice.label, mode)
        } else {
            copy::use_mode(&card.label, mode)
        };
        let tooltip = match (is_collection, appearance) {
            (true, _) => name.clone(),
            (false, Appearance::Light) => copy::LIGHT_ONLY.to_owned(),
            (false, Appearance::Dark) => copy::DARK_ONLY.to_owned(),
        };
        let (outer, inner) = if is_large { (68., 56.) } else { (28., 22.) };
        let id = choice.theme.clone();
        let focus = theme.colors.foreground.opacity(0.6);
        let ring = theme.colors.ring;
        let circle = div()
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(outer))
            .rounded_full()
            .child(preview::circle(&choice.colors, px(inner), theme));
        let circle = if is_large {
            preview::picked(circle, on, icon, theme)
        } else {
            circle.when(on, |it| it.border_2().border_color(ring))
        };
        circle
            .id(SharedString::from(format!("{}-{at}-{is_large}", card.id)))
            .cursor_pointer()
            .tab_index(0)
            .focus_visible(move |style| style.border_2().border_color(focus))
            .role(Role::Button)
            .aria_label(name)
            .aria_selected(on)
            .tooltip(move |window, cx| crate::ui::Tooltip::new(tooltip.clone()).build(window, cx))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                let changes = this.library(cx).choose_half(appearance, id.as_deref());
                this.choose(&changes, cx);
            }))
    }

    /// The round pictures: one palette for each appearance, and below them every variant.
    fn circles(
        &self,
        card: &Card,
        library: &Library,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut large = Vec::new();
        let mut small = Vec::new();
        for appearance in [Appearance::Light, Appearance::Dark] {
            let owner = library.owner(appearance).map(|theme| &theme.id);
            let of: Vec<usize> = (0..card.choices.len())
                .filter(|at| card.choices[*at].appearance == appearance)
                .collect();
            let used = of
                .iter()
                .copied()
                .find(|at| card.choices[*at].theme.as_ref() == owner);
            if let Some(at) = used.or_else(|| of.first().copied()) {
                large.push(self.choice(card, at, true, library, theme, cx));
            }
            if of.len() > 1 {
                small.extend(
                    of.into_iter()
                        .map(|at| self.choice(card, at, false, library, theme, cx)),
                );
            }
        }
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap_2()
            .px_3()
            .pt_3()
            .child(div().flex().justify_center().gap_2p5().children(large))
            .when(!small.is_empty(), |it| {
                it.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .justify_center()
                        .gap_1()
                        .children(small),
                )
            })
    }

    fn card(
        &self,
        card: &Card,
        library: &Library,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let hover = theme.colors.accent.opacity(0.1);
        let focus = theme.colors.ring;
        let tooltip = card.tooltip;
        let themes = match &card.kind {
            Kind::Standard => Vec::new(),
            Kind::Fixed(theme) => vec![theme.clone()],
            Kind::Installed(themes) => themes.clone(),
        };
        let for_card = themes.clone();
        let pick = |themes: Vec<Definition>| {
            move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                cx.stop_propagation();
                if themes.is_empty() {
                    this.choose_theme(None, cx);
                } else {
                    this.choose_collection(&themes, cx);
                }
            }
        };
        div()
            .id(SharedString::from(card.id.clone()))
            .flex()
            .flex_col()
            .justify_between()
            .flex_1()
            .min_w(px(256.))
            .rounded(theme.sizes.radius_xl)
            .border_1()
            .border_color(theme.colors.border.opacity(0.7))
            .bg(theme.colors.card.opacity(0.6))
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .tooltip(move |window, cx| crate::ui::Tooltip::new(tooltip).build(window, cx))
            .on_click(cx.listener(pick(for_card)))
            .child(self.circles(card, library, theme, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_3()
                    .pb_3()
                    .pt_2()
                    .child(
                        div()
                            .id(SharedString::from(format!("{}-use", card.id)))
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .rounded(theme.sizes.radius_sm)
                            .border_1()
                            .border_color(theme.colors.transparent)
                            .tab_index(0)
                            .focus_visible(move |style| style.border_color(focus))
                            .role(Role::Button)
                            .aria_label(copy::use_theme(&card.label))
                            .on_click(cx.listener(pick(themes)))
                            .child(card.label.clone()),
                    )
                    .children(self.card_actions(card, library, cx)),
            )
    }

    fn card_actions(
        &self,
        card: &Card,
        library: &Library,
        cx: &mut Context<Self>,
    ) -> Vec<IconButton> {
        let button = |action: &str, icon: IconName, label: String, tooltip: &'static str| {
            IconButton::new(format!("{}-{action}", card.id), icon)
                .label(label)
                .tooltip(tooltip)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::IconXs)
        };
        // Of a collection the buttons act on the variant in use, else on the first.
        let theme = match &card.kind {
            Kind::Standard => None,
            Kind::Fixed(theme) => Some(theme),
            Kind::Installed(themes) => {
                let used = |theme: &&Definition| {
                    [Appearance::Light, Appearance::Dark]
                        .into_iter()
                        .any(|mode| library.owner(mode).is_some_and(|it| it.id == theme.id))
                };
                themes.iter().find(used).or_else(|| themes.first())
            }
        };
        let label = theme.map_or(copy::ORTRES, |theme| &theme.label);
        let seed = theme.cloned();
        let mut buttons = vec![
            button(
                "duplicate",
                IconName::Copy,
                format!("Duplicate {label}"),
                copy::DUPLICATE_THEME,
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.duplicate(seed.as_ref(), window, cx);
            })),
        ];
        let (Kind::Installed(themes), Some(theme)) = (&card.kind, theme) else {
            return buttons;
        };
        let edited = theme.clone();
        buttons.push(
            button(
                "edit",
                IconName::PenLine,
                format!("Edit {label}"),
                copy::EDIT_THEME,
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.edit(Session::Edit(edited.clone()), window, cx);
            })),
        );
        let exported = theme.clone();
        buttons.push(
            button(
                "export",
                IconName::Upload,
                format!("Export {label}"),
                copy::EXPORT_THEME,
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.export(&exported, cx);
            })),
        );
        let (name, tooltip) = if themes.len() > 1 {
            let name = format!("Remove themes from {}", card.label);
            (name, copy::REMOVE_THEMES)
        } else {
            (format!("Remove {label}"), copy::REMOVE_THEME)
        };
        let removed = themes.clone();
        let of = card.label.clone();
        buttons.push(
            button("remove", IconName::Trash, name, tooltip)
                .variant(ButtonVariant::GhostDestructive)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.ask_removal(&of, removed.clone(), cx);
                })),
        );
        buttons
    }

    fn removal_dialog(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AlertDialog> {
        let removal = self.removal.as_ref()?;
        let many = removal.themes.len() > 1;
        let count = removal.selected.len();
        let dialog = AlertDialog::new("remove-theme")
            .open(true)
            .destructive(true)
            .pending(false)
            .cancel_label(copy::CANCEL)
            .on_open_change(cx.processor(|this, _: bool, _, cx| {
                this.close_dialogs(cx);
            }))
            .on_confirm(cx.listener(|this, _: &ClickEvent, _, cx| this.remove(cx)));
        if !many {
            return Some(
                dialog
                    .title(copy::remove_one(&removal.label))
                    .description(copy::REMOVE_ONE_DESCRIPTION)
                    .confirm_label(copy::REMOVE_THEME),
            );
        }
        let rows = removal.themes.iter().map(|item| {
            let id = item.id.clone();
            let circles = item.modes().into_iter().filter_map(|mode| {
                let colors = item.colors_for(mode)?;
                Some(preview::circle(colors, px(42.), theme))
            });
            div()
                .flex()
                .items_center()
                .gap_3()
                .p_3()
                .rounded(theme.sizes.radius_lg)
                .border_1()
                .border_color(theme.colors.border.opacity(0.7))
                .child(
                    Checkbox::new(SharedString::from(format!("remove-{id}")))
                        .checked(removal.selected.contains(&id))
                        .label(item.label.clone())
                        .on_change(cx.listener(move |this, on: &bool, _, cx| {
                            if let Some(removal) = &mut this.removal {
                                removal.selected.retain(|selected| *selected != id);
                                if *on {
                                    removal.selected.push(id.clone());
                                }
                            }
                            cx.notify();
                        })),
                )
                .child(div().flex_1())
                .children(circles)
        });
        let list = div()
            .id("remove-theme-list")
            .flex()
            .flex_col()
            .gap_2()
            .max_h(px(288.))
            .overflow_y_scroll()
            .px_6()
            .pb_6()
            .children(rows);
        Some(
            dialog
                .title(copy::remove_many(&removal.label))
                .description(copy::REMOVE_MANY_DESCRIPTION)
                .confirm_label(if count == 0 {
                    copy::REMOVE_SELECTED.to_owned()
                } else {
                    format!("{} ({count})", copy::REMOVE_SELECTED)
                })
                .child(list),
        )
    }
}

fn heading(title: &'static str) -> Div {
    div()
        .flex()
        .items_center()
        .min_h_7()
        .text_base()
        .font_weight(FontWeight::SEMIBOLD)
        .child(title)
}

/// The colours a standard tile previews: a theme of its own paints it, but not the Custom one.
fn tile_colors(library: &Library, appearance: Appearance, style: DarkStyle) -> Colors {
    library
        .owner(appearance)
        .filter(|theme| theme.id != CUSTOM_ID)
        .map_or_else(
            || preview::standard(appearance, style),
            |theme| {
                let colors = theme.colors_for(appearance).unwrap_or(&theme.colors);
                colors.clone()
            },
        )
}

fn choices(theme: &Definition, label: &str) -> Vec<Choice> {
    theme
        .modes()
        .into_iter()
        .filter_map(|appearance| {
            Some(Choice {
                theme: Some(theme.id.clone()),
                label: label.to_owned(),
                appearance,
                colors: theme.colors_for(appearance)?.clone(),
            })
        })
        .collect()
}

fn single_tooltip(theme: &Definition) -> &'static str {
    match theme.single() {
        Some(Appearance::Light) => copy::LIGHT_ONLY,
        Some(Appearance::Dark) => copy::DARK_ONLY,
        None => copy::BOTH_MODES,
    }
}

/// Every card, in the order of the web page.
fn cards(library: &Library) -> Vec<Card> {
    let mut cards = vec![Card {
        id: "theme-standard".to_owned(),
        label: copy::ORTRES.to_owned(),
        choices: [Appearance::Light, Appearance::Dark]
            .map(|appearance| Choice {
                theme: None,
                label: copy::ORTRES.to_owned(),
                appearance,
                colors: preview::standard(appearance, DarkStyle::Oled),
            })
            .into(),
        tooltip: copy::BOTH_MODES,
        kind: Kind::Standard,
    }];
    // A saved theme with the same id wins, so the published one has no card then.
    let published = library
        .published
        .iter()
        .filter(|theme| !library.is_installed(&theme.id));
    cards.extend(built_in().iter().chain(published).map(|theme| Card {
        id: format!("theme-{}", theme.id),
        label: theme.label.clone(),
        choices: choices(theme, &theme.label),
        tooltip: single_tooltip(theme),
        kind: Kind::Fixed(theme.clone()),
    }));
    let mut groups: Vec<(String, Vec<Definition>)> = Vec::new();
    for theme in &library.custom {
        let id = match &theme.collection {
            Some(collection) => format!("collection-{}", collection.id),
            None => format!("theme-{}", theme.id),
        };
        match groups.iter_mut().find(|(group, _)| *group == id) {
            Some((_, themes)) => themes.push(theme.clone()),
            None => groups.push((id, vec![theme.clone()])),
        }
    }
    cards.extend(groups.into_iter().map(|(id, themes)| {
        let labels = variant_labels(&themes);
        let first = &themes[0];
        Card {
            id,
            label: first
                .collection
                .as_ref()
                .map_or(&first.label, |collection| &collection.label)
                .clone(),
            choices: themes
                .iter()
                .zip(&labels)
                .flat_map(|(theme, label)| choices(theme, label))
                .collect(),
            tooltip: if themes.len() > 1 {
                copy::FIRST_VARIANTS
            } else {
                single_tooltip(first)
            },
            kind: Kind::Installed(themes),
        }
    }));
    cards
}

/// `collectionVariantLabels`: the names without the words they all start with.
fn variant_labels(themes: &[Definition]) -> Vec<String> {
    let words: Vec<Vec<&str>> = themes
        .iter()
        .map(|theme| theme.label.split_whitespace().collect())
        .collect();
    let Some(first) = words.first() else {
        return Vec::new();
    };
    let shared = (0..first.len())
        .find(|at| {
            words.iter().any(|label| {
                label.get(*at).map(|word| word.to_lowercase()) != Some(first[*at].to_lowercase())
            })
        })
        .unwrap_or(first.len().saturating_sub(1));
    themes
        .iter()
        .zip(&words)
        .map(|(theme, words)| {
            let short = words.get(shared..).unwrap_or_default().join(" ");
            if short.is_empty() {
                theme.label.clone()
            } else {
                short
            }
        })
        .collect()
}

impl Render for ThemesScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let library = self.library(cx);
        let cards: Vec<_> = cards(&library)
            .iter()
            .map(|card| self.card(card, &library, &theme, cx))
            .collect();
        let actions = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(
                Button::new("theme-create")
                    .icon(IconName::Paintbrush)
                    .label(copy::CREATE_THEME)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        let session = Session::New {
                            seed: this.library(cx).active().cloned(),
                            name: String::new(),
                        };
                        this.edit(session, window, cx);
                    })),
            )
            .child(
                Button::new("theme-add")
                    .icon(IconName::Plus)
                    .label(copy::ADD_THEME)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_import(window, cx);
                    })),
            );
        let filler = || div().flex_1().min_w(px(256.)).h_0();
        let mut page = SettingsPageContainer::new("themes-page");
        if let Some(notice) = &self.notice {
            page = page.child(notice.alert(cx.listener(|this, _, _, cx| {
                this.notice = None;
                cx.notify();
            })));
        }
        let colors_and_themes = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading(copy::COLOR_SCHEME).px_4())
            .child(self.mode_tiles(&library, &theme, cx))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_4()
                    .pt_5()
                    .child(heading(copy::THEMES))
                    .child(actions),
            )
            .child(
                // The empty items keep the cards of the last row as wide as the others.
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .children(cards)
                    .child(filler())
                    .child(filler()),
            );
        let page = page.child(mark(
            colors_and_themes.into_any_element(),
            &"appearance".into(),
            copy::APPEARANCE,
            cx,
        ));
        let page = match &self.rows {
            Some(rows) => page.child(rows.clone()),
            None => page,
        };
        let dialog = self
            .removal_dialog(&theme, cx)
            .map(IntoElement::into_any_element)
            .or_else(|| self.import_dialog(&theme, cx));
        div()
            .relative()
            .size_full()
            .track_focus(&self.focus)
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" && this.close_dialogs(cx) {
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .id("settings-themes")
                    .size_full()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(page),
            )
            .children(dialog)
    }
}

/// Lets the page and the editor of a closed window go.
pub fn release(cx: &mut App) {
    editor::release(cx);
    if cx.has_global::<Page>() {
        cx.remove_global::<Page>();
    }
}

pub const SCREEN_ID: &str = "S7";
pub const IMPLEMENTED: bool = true;

pub fn render(_: &mut Shell, _: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    if !cx.has_global::<Page>() {
        let rows = cx.new(AppearanceScreen::new);
        let page = cx.new(|cx| ThemesScreen::new(cx).with_rows(rows));
        cx.set_global(Page(page));
    }
    cx.global::<Page>().0.clone().into_any_element()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
