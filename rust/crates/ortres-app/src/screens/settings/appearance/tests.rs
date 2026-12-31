use std::future::Future as _;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, TestAppContext};
use serde_json::json;

use core::prelude::v1::test;

use super::*;

fn ready<T: 'static>(task: Task<T>) -> T {
    let mut task = std::pin::pin!(task);
    match task
        .as_mut()
        .poll(&mut TaskContext::from_waker(std::task::Waker::noop()))
    {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("the task has not finished; run the executor first"),
    }
}

fn sink() -> (Arc<Mutex<Vec<Value>>>, OnMutation) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&sent);
    let on_mutation: OnMutation = Arc::new(move |changes| {
        sink.lock().unwrap().push(patch_value(changes));
    });
    (sent, on_mutation)
}

#[test]
fn recorded_fixture_has_the_web_defaults_and_resolves_through_f2_tokens() {
    let model = AppearanceModel::recorded();
    assert_eq!(model.settings, AppearanceSettings::default());
    let light = model.resolved_theme();
    assert_eq!(light.appearance, Appearance::Light);
    assert_eq!(light.colors.background, Theme::light().colors.background);
    assert_eq!(light.typography.interface_size, px(16.0));
    assert_eq!(light.typography.prompt_size, px(14.0));
    assert_eq!(light.typography.code_size, px(13.0));
    assert_eq!(light.typography.terminal_size, px(12.0));
    assert_eq!(model.settings.appearance_contrast, 100);
    assert_eq!(model.settings.diff_color_scheme, "red-green");
    assert_eq!(model.settings.dark_style, "gray");
    assert_eq!(model.settings.appearance_mode, "system");
}

#[test]
fn each_setting_change_sends_its_exact_patch() {
    let mut model = AppearanceModel::recorded();
    let (sent, on_mutation) = sink();
    let cases = [
        ("appearanceMode", json!("dark")),
        ("themeId", json!("nord")),
        ("darkStyle", json!("oled")),
        ("appearanceContrast", json!(150)),
        ("diffColorScheme", json!("blue-orange")),
        ("glassOpacity", json!(65)),
        ("chatWidth", json!("wide")),
        ("fontFamilyInterface", json!("Inter")),
        ("fontFamilyPrompt", json!("Mono")),
        ("fontFamilyCode", json!("JetBrains Mono")),
        ("fontFamilyTerminal", json!("Cascadia Mono")),
        ("fontSizeInterface", json!(18.0)),
        ("fontSizePrompt", json!(15.0)),
        ("fontSizeCode", json!(14.0)),
        ("fontSizeTerminal", json!(13.0)),
    ];
    for (key, value) in cases.clone() {
        model.mutate(&[(key, value.clone())], &on_mutation);
    }
    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), cases.len());
    for (index, (key, value)) in cases.into_iter().enumerate() {
        assert_eq!(sent[index], json!({ key: value }));
    }
    assert!(model.settings.appearance_contrast == 150);
    assert!(model.settings.dark_style == "oled");
    assert!(model.settings.diff_color_scheme == "blue-orange");
    assert!(model.settings.chat_width == "wide");
    assert!(model.settings.font_size_code == 14.0);
}

#[test]
fn contrast_and_font_sizes_are_clamped_like_the_web_panel() {
    let mut model = AppearanceModel::recorded();
    let (_, on_mutation) = sink();
    model.mutate(&[("appearanceContrast", json!(250))], &on_mutation);
    assert!(model.settings.appearance_contrast == 100);
    model.mutate(&[("appearanceContrast", json!(40))], &on_mutation);
    assert!(model.settings.appearance_contrast == 100);
    model.mutate(&[("fontSizeInterface", json!(30.0))], &on_mutation);
    assert!(model.settings.font_size_interface == 20.0);
    model.mutate(&[("fontSizeInterface", json!(4.0))], &on_mutation);
    assert!(model.settings.font_size_interface == 12.0);
    model.mutate(&[("fontSizeCode", json!(2.0))], &on_mutation);
    assert!(model.settings.font_size_code == 10.0);
    model.mutate(&[("fontSizeTerminal", json!(99.0))], &on_mutation);
    assert!(model.settings.font_size_terminal == 20.0);
    let theme = model.resolved_theme();
    assert_eq!(theme.typography.interface_size, px(12.0));
    assert_eq!(theme.typography.code_size, px(10.0));
    assert_eq!(theme.typography.terminal_size, px(20.0));
}

#[test]
fn system_mode_follows_the_system_dark_state_and_oled_style_is_resolved() {
    let model = AppearanceModel::from_fixture(&json!({
        "settings": {
            "appearanceMode": "system",
            "darkStyle": "oled",
            "diffColorScheme": "blue-orange",
            "appearanceContrast": 200
        },
        "systemDark": true
    }));
    let theme = model.resolved_theme();
    assert_eq!(theme.appearance, Appearance::Dark);
    assert_eq!(theme.dark_style, DarkStyle::Oled);
    assert_eq!(theme.diff_scheme, DiffColorScheme::BlueOrange);
    assert_eq!(theme.contrast.0, 200);
    let model = AppearanceModel::from_fixture(&json!({
        "settings": { "appearanceMode": "light" },
        "systemDark": true
    }));
    assert_eq!(model.resolved_theme().appearance, Appearance::Light);
}

#[test]
fn resets_use_web_defaults_and_read_only_never_patches() {
    let mut model = AppearanceModel::recorded();
    let (sent, on_mutation) = sink();
    model.mutate(&[("darkStyle", json!("oled"))], &on_mutation);
    assert!(!model.is_default("darkStyle"));
    let reset = model.reset_value("darkStyle").unwrap();
    model.mutate(&[("darkStyle", reset)], &on_mutation);
    assert!(model.is_default("darkStyle"));
    assert_eq!(model.settings.dark_style, "gray");
    assert_eq!(sent.lock().unwrap().len(), 2);

    let mut model = AppearanceModel::from_fixture(&json!({ "canWrite": false }));
    let (sent, on_mutation) = sink();
    model.mutate(&[("appearanceContrast", json!(150))], &on_mutation);
    assert!(sent.lock().unwrap().is_empty());
    assert!(model.settings.appearance_contrast == 100);
}

#[test]
fn source_copy_exists_in_the_web_settings() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/settings/AppearanceSettingsPanel.tsx",
        "apps/web/src/components/settings/SettingsPanels.tsx",
        "apps/web/src/components/settings/TypographySettings.tsx",
        "apps/web/src/components/settings/settingsSearch.ts",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources);
    for text in [
        copy::COLORS_AND_THEMES,
        copy::INTERFACE,
        copy::TYPOGRAPHY,
        copy::CONTRAST,
        copy::CONTRAST_DESCRIPTION,
        copy::RESET_CONTRAST,
        copy::GLASS_OPACITY,
        copy::GLASS_OPACITY_DESCRIPTION,
        copy::RESET_GLASS_OPACITY,
        copy::CHAT_WIDTH,
        copy::CHAT_WIDTH_DESCRIPTION,
        copy::RESET_CHAT_WIDTH,
        copy::COMFORTABLE,
        copy::COMFORTABLE_DEFAULT,
        copy::WIDE,
        copy::FULL,
        copy::DIFF_COLORS,
        copy::INTERFACE_FONT_DESCRIPTION,
        copy::PROMPT_FONT_DESCRIPTION,
        copy::CODE_FONT_DESCRIPTION,
        copy::TERMINAL_FONT_DESCRIPTION,
        copy::MONOSPACE_FONT,
        copy::MONOSPACE_FONT_DESCRIPTION,
    ] {
        assert!(
            sources.contains(&squash(text)),
            "copy is not from the web app: {text}"
        );
    }
}

#[gpui_kit::test]
fn renders_light_dark_and_oled_through_theme_tokens(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for fixture in [
        json!({ "settings": { "appearanceMode": "light" } }),
        json!({ "settings": { "appearanceMode": "dark", "darkStyle": "gray" } }),
        json!({ "settings": { "appearanceMode": "dark", "darkStyle": "oled", "appearanceContrast": 160 } }),
    ] {
        let model = AppearanceModel::from_fixture(&fixture);
        let theme = model.resolved_theme();
        let opening = cx.update(|cx| open_screen(cx, theme, model, Arc::new(|_| {})));
        cx.run_until_parked();
        let (window, _) = ready(opening).expect("the appearance window opens");
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.remove_window();
        })
        .expect("the appearance screen draws");
        cx.run_until_parked();
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}
