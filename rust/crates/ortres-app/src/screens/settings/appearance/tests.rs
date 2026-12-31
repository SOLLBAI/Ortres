use core::prelude::v1::test;

use gpui_kit::TestAppContext;

use super::*;

#[gpui_kit::test]
fn a_font_goes_back_to_its_default(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let (screen, window) = cx.add_window_view(|_, cx| AppearanceScreen::new(cx));
    screen.update(window, |screen, cx| {
        fields::save(screen, Place::Device, "fontSizeCode", json!(16), cx);
        fields::save(screen, Place::Device, "fontFamilyCode", json!("Mono"), cx);
        let stored = screen.stored(cx);
        assert_eq!(size_of(&stored, &CODE_FONT), 16);
        screen.reset_font(&CODE_FONT, cx);
        let stored = screen.stored(cx);
        assert_eq!(size_of(&stored, &CODE_FONT), 13);
        assert_eq!(family_of(&stored, "fontFamilyCode"), "");
        assert!(screen.notice.is_none());
    });
    window.run_until_parked();
}

#[gpui_kit::test]
fn separate_fonts_stays_chosen_and_offers_the_terminal_font(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let titles = |screen: &AppearanceScreen, cx: &App| {
        let rows = font_rows(&screen.stored(cx));
        rows.iter().map(|font| font.title).collect::<Vec<_>>()
    };
    let (first, window) = cx.add_window_view(|_, cx| AppearanceScreen::new(cx));
    first.update(window, |screen, cx| {
        assert_eq!(
            titles(screen, cx),
            [copy::INTERFACE_FONT, copy::MONOSPACE_FONT]
        );
        screen.set_separate_fonts(true, cx);
    });
    let (next, window) = cx.add_window_view(|_, cx| AppearanceScreen::new(cx));
    next.update(window, |screen, cx| {
        assert_eq!(titles(screen, cx).last(), Some(&copy::TERMINAL_FONT));
    });
    window.run_until_parked();
}

#[test]
fn source_copy_exists_in_the_web_settings() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "settings/AppearanceSettingsPanel.tsx",
        "settings/TypographySettings.tsx",
        "settings/AdvancedSettings.tsx",
        "settings/ThreadDetailsItemsRow.tsx",
        "settings/settingsSearch.ts",
    ] {
        sources.push_str(
            &std::fs::read_to_string(root.join("apps/web/src/components").join(file))
                .unwrap_or_default(),
        );
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources);
    for text in [
        copy::INTERFACE,
        copy::CONTRAST,
        copy::CONTRAST_DESCRIPTION,
        copy::RESET_CONTRAST,
        copy::CHAT_WIDTH,
        copy::CHAT_WIDTH_DESCRIPTION,
        copy::RESET_CHAT_WIDTH,
        copy::COMFORTABLE_DEFAULT,
        copy::WIDE,
        copy::FULL,
        copy::EFFORT_DISPLAY,
        copy::EFFORT_DISPLAY_DESCRIPTION,
        copy::RESET_EFFORT_DISPLAY,
        copy::WORD_DEFAULT,
        copy::BARS,
        copy::THREAD_DETAILS,
        copy::THREAD_DETAILS_DESCRIPTION,
        copy::RESET_THREAD_DETAILS,
        copy::COMPOSER_CONTEXT,
        copy::COMPOSER_CONTEXT_DESCRIPTION,
        copy::RESET_COMPOSER_CONTEXT,
        copy::ADVANCED,
        copy::TYPOGRAPHY,
        copy::USE_MONOSPACE_FONT,
        copy::USE_MONOSPACE_FONT_DESCRIPTION,
        copy::RESET_USE_MONOSPACE_FONT,
        copy::INTERFACE_FONT,
        copy::INTERFACE_FONT_DESCRIPTION,
        copy::RESET_INTERFACE_FONT,
        copy::INTERFACE_FONT_SIZE,
        copy::PROMPT_FONT,
        copy::PROMPT_FONT_DESCRIPTION,
        copy::RESET_PROMPT_FONT,
        copy::PROMPT_FONT_SIZE,
        copy::CODE_FONT,
        copy::CODE_FONT_DESCRIPTION,
        copy::RESET_CODE_FONT,
        copy::CODE_FONT_SIZE,
        copy::MONOSPACE_FONT,
        copy::MONOSPACE_FONT_DESCRIPTION,
        copy::RESET_MONOSPACE_FONT,
        copy::TERMINAL_FONT,
        copy::TERMINAL_FONT_DESCRIPTION,
        copy::RESET_TERMINAL_FONT,
        copy::TERMINAL_FONT_SIZE,
        copy::FONT_FAMILY,
        copy::SYSTEM_DEFAULT,
        copy::SYSTEM_MONOSPACE,
        copy::WORD_WRAP,
        copy::WORD_WRAP_DESCRIPTION,
        copy::RESET_WORD_WRAP,
        copy::WRAP_BY_DEFAULT,
        copy::SEPARATE_FONTS,
        copy::SEPARATE_FONTS_DESCRIPTION,
    ] {
        assert!(
            sources.contains(&squash(text)),
            "copy is not from the web app: {text}"
        );
    }
}

#[gpui_kit::test]
fn thread_details_go_back_to_what_the_card_starts_with(cx: &mut TestAppContext) {
    use crate::screens::thread::panel::details::items::{self, Item};

    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let (screen, window) = cx.add_window_view(|_, cx| AppearanceScreen::new(cx));
    screen.update(window, |screen, cx| {
        let hidden = json!({ "changes": false, "usage": true });
        fields::save(screen, Place::Device, "threadDetailsItems", hidden, cx);
        let card = items::preferences(cx);
        assert!(!items::is_shown(Item::Changes, &card));
        assert!(items::is_shown(Item::Usage, &card));
        screen.reset_thread_details(cx);
        let card = items::preferences(cx);
        assert!(items::is_shown(Item::Changes, &card));
        assert!(!items::is_shown(Item::Usage, &card));
    });
    window.run_until_parked();
}
