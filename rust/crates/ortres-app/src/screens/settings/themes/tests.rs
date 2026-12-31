use core::prelude::v1::test;
use serde_json::{Value, json};

use super::definition::{opposite, set_family, vivid};
use super::draft::Draft;
use super::vscode::parse_import;
use super::*;
use crate::theme::{platform_code_font, platform_interface_font};

fn golden() -> Value {
    serde_json::from_str(include_str!("golden.json")).unwrap()
}

/// The colours that differ from the ones the web app made.
fn differences(colors: &Colors, expected: &Value) -> Vec<String> {
    let expected = expected.as_object().unwrap();
    assert!(!expected.is_empty());
    let near = |value: &str, wanted: &str| {
        let hex = |value: &str| color::to_hex(value).unwrap();
        let bytes = |value: &str| {
            u32::from_str_radix(&hex(value)[1..7], 16)
                .unwrap()
                .to_be_bytes()
        };
        bytes(value)
            .iter()
            .zip(bytes(wanted))
            .all(|(own, web)| own.abs_diff(web) <= 1)
    };
    expected
        .iter()
        .filter_map(|(role, wanted)| {
            let wanted = wanted.as_str().unwrap();
            let own = colors.get(role).map_or("missing", String::as_str);
            (own == "missing" || !near(own, wanted)).then(|| format!("{role}: {own} / {wanted}"))
        })
        .collect()
}

#[test]
fn two_colours_make_the_palette_of_the_web_app() {
    let golden = golden();
    let seed = |digits: &str| format!("#{digits}");
    let dark = vivid(Appearance::Dark, &seed("1e1e2e"), &seed("cba6f7"));
    assert_eq!(differences(&dark, &golden["vividDark"]), [""; 0]);
    let light = vivid(Appearance::Light, &seed("fffaf0"), &seed("0f766e"));
    assert_eq!(differences(&light, &golden["vividLight"]), [""; 0]);
}

#[test]
fn one_colour_takes_its_family_along() {
    for case in golden()["families"].as_array().unwrap() {
        let appearance = definition::appearance_from(case["appearance"].as_str().unwrap()).unwrap();
        let before = definition::default_colors(appearance);
        let role = case["role"].as_str().unwrap();
        let after = set_family(appearance, &before, role, case["value"].as_str().unwrap());
        assert_eq!(differences(&after, &case["changed"]), [""; 0], "{role}");
    }
}

#[test]
fn a_visual_studio_code_theme_reads_like_in_the_web_app() {
    let golden = &golden()["vscode"];
    let theme = parse_import(&golden["source"].to_string()).unwrap();
    let expected = &golden["theme"];
    assert_eq!(theme.id, expected["id"].as_str().unwrap());
    assert_eq!(theme.appearance, Appearance::Dark);
    assert_eq!(differences(&theme.colors, &expected["colors"]), [""; 0]);
}

#[test]
fn names_become_the_ids_of_the_web_app() {
    for pair in golden()["ids"].as_array().unwrap() {
        let name = pair[0].as_str().unwrap();
        assert_eq!(definition::id_from_name(name), pair[1].as_str().unwrap());
    }
    for pair in golden()["hex"].as_array().unwrap() {
        let hex = color::to_hex(pair[0].as_str().unwrap());
        assert_eq!(hex.as_deref(), pair[1].as_str());
    }
}

/// The library after `changes`.
fn after(library: &Library, changes: &[Change]) -> Library {
    let recorded: Value = serde_json::from_str(include_str!("fixture.json")).unwrap();
    let mut values = library.values().clone();
    for (key, value) in changes {
        values[*key] = value.clone();
    }
    Library::new(values, Some(&recorded["config"]), library.system)
}

fn owners(library: &Library) -> [Option<&str>; 2] {
    [Appearance::Light, Appearance::Dark]
        .map(|appearance| library.owner(appearance).map(|theme| theme.id.as_str()))
}

#[test]
fn each_appearance_can_have_a_theme_of_its_own() {
    let library = Library::recorded();
    assert_eq!(
        owners(&library),
        [Some("harbor-light"), Some("harbor-storm")]
    );
    let library = after(
        &library,
        &library.choose_half(Appearance::Light, Some("aurora")),
    );
    assert_eq!(owners(&library), [Some("aurora"), Some("harbor-storm")]);
    let library = after(&library, &library.choose_half(Appearance::Light, None));
    assert_eq!(owners(&library), [None, Some("harbor-storm")]);
    // One theme for both, then the light half back to the standard look.
    let ocean = built_in()[2].id.as_str();
    let library = after(&library, &library.choose(ocean));
    assert_eq!(owners(&library), [Some(ocean), Some(ocean)]);
    let library = after(&library, &library.choose_half(Appearance::Light, None));
    assert_eq!(owners(&library), [None, Some(ocean)]);
    assert_eq!(library.mode(), Mode::Only(Appearance::Light));
}

#[test]
fn a_standard_tile_leaves_a_theme_somebody_made() {
    let library = Library::recorded();
    let library = after(
        &library,
        &library.choose_mode(Mode::Only(Appearance::Dark), Some("oled")),
    );
    assert_eq!(owners(&library), [None, None]);
    assert_eq!(library.appearance(), Appearance::Dark);
    assert_eq!(library.dark_style(), DarkStyle::Oled);
}

#[test]
fn a_removed_theme_gives_its_place_back() {
    let library = Library::recorded();
    let library = after(&library, &library.remove(&["harbor-light".to_owned()]));
    assert_eq!(owners(&library), [None, Some("harbor-storm")]);
    assert!(!library.is_installed("harbor-light"));
    assert!(library.is_installed("harbor-dark"));
}

#[test]
fn the_custom_theme_starts_light_and_can_start_over() {
    let library = after(&Library::recorded(), &Library::recorded().choose_custom());
    assert_eq!(owners(&library), [Some(CUSTOM_ID); 2]);
    assert_eq!(library.appearance(), Appearance::Light);
    let library = after(&library, &[library.reset_custom(Base::System)]);
    assert_eq!(library.active().unwrap().modes().len(), 2);
}

#[test]
fn themes_this_version_cannot_read_stay_stored() {
    let library = Library::new(
        json!({ "ortres:themes:v1": [{ "id": "later", "shape": 2 }] }),
        None,
        Appearance::Light,
    );
    let theme = built_in()[0].renamed("Mine").unwrap();
    let library = after(&library, &[library.install(&[theme])]);
    assert!(library.is_installed("later") && library.is_installed("mine"));
    assert_eq!(library.custom.len(), 1);
}

#[test]
fn the_fonts_of_the_platform_stand_in_for_the_users_own() {
    let fonts = |values| {
        let typography = Library::new(values, None, Appearance::Light)
            .theme()
            .typography;
        [
            typography.interface_font_family,
            typography.code_font_family,
        ]
    };
    let (sans, code) = (platform_interface_font(), platform_code_font());
    assert_eq!(fonts(json!({})), [sans, code]);
    let own = json!({ "fontFamilySans": " Avenir ", "fontFamilyCode": "Fira Code" });
    assert_eq!(
        fonts(own),
        [format!("Avenir, {sans}"), format!("Fira Code, {code}")]
    );
    assert_eq!(fonts(json!({ "fontMonospace": true })), [code, code]);
}

#[test]
fn the_terminal_has_its_own_font_only_with_separate_fonts() {
    let typography = |values| {
        let typography = Library::new(values, None, Appearance::Light)
            .theme()
            .typography;
        (typography.terminal_font_family, typography.terminal_size)
    };
    let code = platform_code_font();
    let mut values = json!({
        "fontFamilyCode": "Fira Code",
        "fontSizeCode": 15,
        "fontFamilyTerminal": "Iosevka",
        "fontSizeTerminal": 10,
    });
    let shared = (format!("Fira Code, {code}"), gpui_kit::px(15.));
    assert_eq!(typography(values.clone()), shared);
    values["ortres:typography-advanced"] = json!(true);
    let own = (format!("Iosevka, {code}"), gpui_kit::px(10.));
    assert_eq!(typography(values.clone()), own);
    values["fontFamilyTerminal"] = json!("");
    assert_eq!(typography(values), (code.to_owned(), gpui_kit::px(10.)));
}

#[test]
fn cards_follow_the_web_page_and_group_collections() {
    let cards = cards(&Library::recorded());
    let labels: Vec<&str> = cards.iter().map(|card| card.label.as_str()).collect();
    assert_eq!(labels.first(), Some(&copy::ORTRES));
    assert_eq!(
        labels[labels.len() - 3..],
        ["Team Sunrise", "Aurora", "Harbor"]
    );
    let harbor = cards.last().unwrap();
    let variants: Vec<&str> = harbor.choices.iter().map(|it| it.label.as_str()).collect();
    assert_eq!(variants, ["Light", "Dark", "Storm"]);
}

#[test]
fn a_new_theme_with_a_known_name_adds_the_missing_palette() {
    let library = Library::recorded();
    let mut draft = Draft::new(None, None, "", Appearance::Light);
    assert_eq!(draft.save(&library).unwrap_err(), copy::NAME_FIRST);
    draft.name = "aurora".to_owned();
    draft.follow_merge(&library);
    assert_eq!(draft.appearance, Appearance::Dark);
    assert!(draft.lock_reason(Appearance::Light, &library).is_some());
    let saved = draft.save(&library).unwrap();
    assert_eq!(saved.theme.id, "aurora");
    assert_eq!(saved.theme.modes().len(), 2);
    assert!(saved.choose && saved.retired.is_none());
}

#[test]
fn an_edited_theme_keeps_its_id_and_collection() {
    let library = Library::recorded();
    let storm = library.find("harbor-storm").cloned().unwrap();
    let mut draft = Draft::new(Some(storm.clone()), None, "", Appearance::Light);
    assert_eq!(draft.appearance, Appearance::Dark);
    draft.name = "Night".to_owned();
    let accent = format!("#{}", "ff8800");
    draft.set_color("accent", &accent);
    let saved = draft.save(&library).unwrap();
    assert_eq!(saved.theme.id, storm.id);
    assert_eq!(saved.theme.collection, storm.collection);
    assert_eq!(saved.theme.label, "Night");
    assert_ne!(saved.theme.colors["accent"], storm.colors["accent"]);
    assert!(!saved.choose);
    // A palette the other theme has already cannot move there.
    draft.name = "Harbor Dark".to_owned();
    assert!(draft.save(&library).is_err());
    assert_eq!(opposite(draft.appearance), Appearance::Light);
}

fn start(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
        cx.set_global(Live::offline());
    });
}

#[gpui_kit::test]
fn a_chosen_mode_and_a_new_theme_are_saved(cx: &mut TestAppContext) {
    start(cx);
    let (screen, window) = cx.add_window_view(|_, cx| ThemesScreen::new(cx));
    window.run_until_parked();
    screen.update_in(window, |screen, window, cx| {
        let changes = screen
            .library(cx)
            .choose_mode(Mode::Only(Appearance::Dark), Some("gray"));
        screen.choose(&changes, cx);
        screen.duplicate(None, window, cx);
        assert_eq!(screen.library(cx).mode(), Mode::Only(Appearance::Dark));
    });
    window.run_until_parked();
    assert!(window.update(|_, cx| overlay(cx).is_some()));
    window.update(|_, cx| editor::submit_open(cx));
    window.run_until_parked();
    assert!(window.update(|_, cx| overlay(cx).is_none()));
    let library = window.update(|_, cx| Library::read(cx));
    assert_eq!(library.active().unwrap().label, "Ortres copy");
    assert_eq!(library.appearance(), Appearance::Dark);
}

#[gpui_kit::test]
fn asks_before_a_collection_goes(cx: &mut TestAppContext) {
    start(cx);
    let (screen, window) = cx.add_window_view(|_, cx| ThemesScreen::recorded(cx));
    window.run_until_parked();
    screen.update(window, |screen, cx| {
        let themes = Library::recorded().custom[1..].to_vec();
        screen.ask_removal("Harbor", themes, cx);
        // Nothing is ticked yet, so nothing goes.
        screen.remove(cx);
        assert!(screen.removal.is_some());
    });
    window.run_until_parked();
    screen.update(window, |screen, cx| assert!(screen.close_dialogs(cx)));
}

#[test]
fn the_chat_width_sets_how_wide_the_messages_grow() {
    let lane = |chosen: &str| {
        let values = serde_json::json!({ "chatWidth": chosen });
        let library = Library::new(values, None, Appearance::Light);
        f32::from(library.theme().sizes.chat_content_max_width)
    };
    assert_eq!(lane("comfortable"), 736.);
    assert_eq!(lane("wide"), 1152.);
    assert!(lane("full") > 10_000.);
}
