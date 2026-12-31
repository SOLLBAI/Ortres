//! "Restore device defaults" (`useSettingsRestore`): the choices kept on this device that differ
//! from what the web app starts with. A server's own settings reset from their rows.

use gpui_kit::assets::IconName;
use gpui_kit::component::notification::Notification;
use gpui_kit::*;
use serde_json::{Value, json};

use crate::live::commands::{Question, ask, notify};
use crate::live::{self, Live};
use crate::screens::settings::themes;
use crate::ui::{Button, ButtonSize, ButtonVariant};

use super::strings as s;

/// The label the question names, the preference's key and its default. Neighbours with one label
/// are one choice.
#[rustfmt::skip]
fn defaults() -> Vec<(&'static str, &'static str, Value)> {
    vec![
        ("Theme", "ortres:theme", json!("system")),
        ("Follow system", "ortres:theme-appearance-mode", json!("system")),
        ("Theme mix", "ortres:theme-halves:v1", Value::Null),
        ("Contrast", "appearanceContrast", json!(100)),
        ("Glass opacity", "glassOpacity", json!(80)),
        ("Diff colors", "diffColorScheme", json!("red-green")),
        ("Chat width", "chatWidth", json!("comfortable")),
        ("HTML preview width", "htmlPreviewWidth", json!("chat")),
        ("Effort display", "effortDisplay", json!("label")),
        ("Render math", "mathRenderingEnabled", json!(false)),
        ("Panel animations", "panelAnimationDurationMs", json!(0)),
        ("Environment identification", "environmentIdentificationMode", json!("artwork")),
        ("Language", "language", json!("en")),
        ("Time format", "timestampFormat", json!("locale")),
        ("Thread notifications", "notificationMode", json!("off")),
        ("In-app notifications", "inAppNotificationsEnabled", json!(false)),
        ("Project Grouping", "sidebarProjectGroupingMode", json!("repository")),
        ("Project order", "sidebarProjectSortOrder", json!("updated_at")),
        ("Working section", "sidebarWorkingShelfEnabled", json!(true)),
        ("Word wrap", "wordWrap", json!(true)),
        ("Composer context", "persistComposerContextStrip", json!(false)),
        ("Interface font", "fontFamilySans", json!("")),
        ("Interface font", "fontSizeInterface", json!(16)),
        ("Prompt font", "fontFamilyComposer", json!("")),
        ("Prompt font", "fontSizePrompt", json!(14)),
        ("Code font", "fontFamilyCode", json!("")),
        ("Code font", "fontSizeCode", json!(13)),
        ("Terminal font", "fontFamilyTerminal", json!("")),
        ("Terminal font", "fontSizeTerminal", json!(12)),
        ("Default diff file state", "diffFilesCollapsed", json!(true)),
        ("Diff whitespace changes", "diffIgnoreWhitespace", json!(true)),
        ("Diff layout", "diffLayout", json!("stacked")),
        ("Open pull requests and changes panels proactively", "proactivePanelsEnabled", json!(false)),
        ("Show skills in slash menu", "showSkillsInSlashMenu", json!(true)),
        ("Rich text composer", "composerRichTextEnabled", json!(true)),
        ("Send shortcut", "sendShortcut", json!("enter")),
        ("Follow-up behavior", "followUpBehavior", json!("steer")),
        ("Open subagents and side chats in", "sideThreadOpenTarget", json!("panel")),
        ("Tool calls in chat", "toolCallVisibility", json!("showAll")),
        ("Screen reader announcements", "screenReaderAnnouncements", json!("status")),
        ("Screen reader window title", "screenReaderWindowTitle", json!(false)),
        ("Default thread environment", "defaultThreadEnvironmentId", Value::Null),
        ("Unpin confirmation", "confirmThreadUnpin", json!(false)),
        ("Archive confirmation", "confirmThreadArchive", json!(false)),
        ("Terminal close confirmation", "confirmTerminalClose", json!(true)),
        ("Delete confirmation", "confirmThreadDelete", json!(true)),
        ("Quit shortcut", "confirmQuit", json!("hold")),
        ("Browser viewport", "browserDefaultViewport", json!({ "_tag": "fill" })),
        ("Browser zoom", "browserDefaultZoomFactor", json!(1)),
        ("Browser appearance", "browserDefaultAppearance", json!("system")),
        ("Recording frame rate", "browserRecordingFrameRate", json!(30)),
        ("Recording key presses", "browserRecordingShowKeyPresses", json!(false)),
        ("Recording mouse presses", "browserRecordingShowMousePresses", json!(false)),
        ("Open links in", "browserLinkTarget", json!("system")),
        ("Search engine", "browserSearchEngine", json!("duckduckgo")),
        ("Search engine", "browserCustomSearchUrl", json!("")),
        ("Floating preview", "browserAutoShowFloatingPreview", json!(true)),
        ("Sleep hidden tabs", "browserSleepAfterMinutes", json!(10)),
        ("Open pull requests in Ortres", "pullRequestLinksOpenInApp", json!(true)),
    ]
}

fn differs(held: &Value, default: &Value) -> bool {
    match (held.as_f64(), default.as_f64()) {
        (Some(held), Some(default)) => (held - default).abs() > f64::EPSILON,
        _ => held != default,
    }
}

/// The names and the keys of what a restore would reset.
fn changed(preferences: &Value) -> (Vec<&'static str>, Vec<&'static str>) {
    let (mut labels, mut keys) = (Vec::new(), Vec::new());
    for (label, key, default) in defaults() {
        let held = preferences.get(key);
        if held.is_some_and(|held| differs(held, &default)) {
            if labels.last() != Some(&label) {
                labels.push(label);
            }
            keys.push(key);
        }
    }
    (labels, keys)
}

pub(super) fn button(cx: &App) -> Button {
    let preferences = Live::get(cx).map(|live| live.preferences().values());
    let (labels, keys) = preferences.map(changed).unwrap_or_default();
    Button::new("settings-restore")
        .icon(IconName::RotateCcw)
        .label(s::RESTORE)
        .variant(ButtonVariant::Ghost)
        .size(ButtonSize::Xs)
        .disabled(keys.is_empty())
        .on_click(move |_, window, cx| {
            let question = Question {
                title: s::RESTORE_TITLE.into(),
                description: s::RESTORE_DETAIL
                    .replace("{settings}", &labels.join(", "))
                    .into(),
                confirm: s::RESTORE_CONFIRM.into(),
                destructive: true,
            };
            let keys = keys.clone();
            ask(window, cx, question, move |window, cx| {
                if let Err(error) = live::reset_preferences(cx, &keys) {
                    let note = Notification::error(error.to_string());
                    notify(window.window_handle(), note, cx);
                }
                themes::apply(cx);
            });
        })
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn only_choices_away_from_the_default_are_named_and_reset() {
        let preferences = json!({
            "wordWrap": true,
            "glassOpacity": 80.0,
            "confirmThreadDelete": false,
            "fontSizeCode": 15,
            "fontFamilyCode": "Iosevka",
            "unknown": 1,
        });
        let (labels, keys) = changed(&preferences);
        assert_eq!(labels, ["Code font", "Delete confirmation"]);
        assert_eq!(
            keys,
            ["fontFamilyCode", "fontSizeCode", "confirmThreadDelete"]
        );
    }
}
