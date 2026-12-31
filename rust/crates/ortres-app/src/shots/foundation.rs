//! Pictures of what every screen shares: the shell, the controls and markdown.

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::IconName;
use gpui_kit::*;
use ortres_app::shell::Shell;
use ortres_app::shell::route::Route;
use ortres_app::theme::Theme;
use ortres_app::ui::input::input_state;
use ortres_app::ui::markdown::{MarkdownOptions, markdown_view};
use ortres_app::ui::select::select_state;
use ortres_app::ui::{
    Alert, AlertVariant, Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, Empty, Failed,
    InheritanceState, InputField, ListRow, SegmentedTab, SegmentedTabs, Select, SelectOption,
    SettingsPageContainer, SettingsRow, SettingsSection, Skeleton, Spinner, Switch, TabItem, Tabs,
};

pub fn shell(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    let theme = theme.clone();
    cx.new(|cx| {
        Shell::new(window, cx)
            .with_theme(theme)
            .with_route(Route::parse("/settings/general"))
    })
    .into()
}

struct Controls {
    theme: Theme,
    input: Entity<component::input::InputState>,
    select: Entity<ortres_app::ui::select::SelectState>,
}

pub fn controls(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    let theme = theme.clone();
    let input = input_state(window, cx, "Search settings");
    let select = select_state(
        vec![
            SelectOption::new("system", "System"),
            SelectOption::new("dark", "Dark"),
        ],
        Some(0),
        window,
        cx,
    );
    cx.new(|_| Controls {
        theme,
        input,
        select,
    })
    .into()
}

impl Render for Controls {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let buttons = [
            ("Default", ButtonVariant::Default),
            ("Outline", ButtonVariant::Outline),
            ("Secondary", ButtonVariant::Secondary),
            ("Ghost", ButtonVariant::Ghost),
            ("Destructive", ButtonVariant::Destructive),
        ];
        let badges = [
            ("Default", BadgeVariant::Default),
            ("Info", BadgeVariant::Info),
            ("Success", BadgeVariant::Success),
            ("Warning", BadgeVariant::Warning),
            ("Error", BadgeVariant::Error),
        ];
        let settings = SettingsPageContainer::new("page").child(
            SettingsSection::new("section", "General")
                .child(
                    SettingsRow::new("row-switch", "Confirm before deleting")
                        .description("Ask before a thread is deleted.")
                        .inheritance(InheritanceState::Project)
                        .control(Switch::new("switch").checked(true)),
                )
                .child(
                    SettingsRow::new("row-select", "Theme")
                        .description("Follow the system, or always use one.")
                        .control(Select::new("select", self.select.clone())),
                )
                .child(
                    SettingsRow::new("row-managed", "Updates")
                        .managed(true, Some("Set by your organization"))
                        .control(Switch::new("switch-off").disabled(true)),
                ),
        );
        let left = v_flex()
            .flex_1()
            .min_w_0()
            .gap_4()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .children(buttons.map(|(label, variant)| {
                        Button::new(format!("button-{label}"))
                            .label(label)
                            .variant(variant)
                            .size(ButtonSize::Sm)
                    })),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .children(badges.map(|(label, variant)| {
                        Badge::new(format!("badge-{label}"), label).variant(variant)
                    })),
            )
            .child(InputField::new("input", self.input.clone()))
            .child(Tabs::new(
                "tabs",
                vec![TabItem::new("open", "Open"), TabItem::new("done", "Done")],
                "open",
            ))
            .child(SegmentedTabs::new(
                "segments",
                vec![
                    SegmentedTab::new("tasks", "Tasks").badge("3"),
                    SegmentedTab::new("rules", "Rules"),
                ],
                "tasks",
            ))
            .child(settings);
        let right = v_flex()
            .flex_1()
            .min_w_0()
            .gap_4()
            .child(
                Alert::new("alert")
                    .variant(AlertVariant::Warning)
                    .title("Two checkouts use this branch")
                    .description("Changes in one do not show in the other."),
            )
            .child(
                Failed::new("failed", "The list did not load")
                    .description("The server did not answer.")
                    .on_retry(|_, _, _| {}),
            )
            .child(
                ListRow::new("list-row", "A row of a list")
                    .icon(IconName::File)
                    .description("With a second line"),
            )
            .child(
                h_flex()
                    .gap_4()
                    .child(Spinner::new("spinner"))
                    .child(Skeleton::new("skeleton").size(px(160.), px(16.))),
            )
            .child(
                Empty::new("empty")
                    .title("Nothing here yet")
                    .description("Threads that you archive are listed here."),
            );
        h_flex()
            .size_full()
            .items_start()
            .gap_6()
            .p_6()
            .bg(self.theme.colors.background)
            .text_color(self.theme.colors.foreground)
            .text_size(self.theme.typography.interface_size)
            .child(left)
            .child(right)
    }
}

const MARKDOWN: &str = r#"## Findings

The list is read **twice**, once in [store.rs](/work/project/src/store.rs#L42) and once in `view.rs`.

- [x] Read it once
- [ ] Measure again

| File | Before | After |
| --- | ---: | ---: |
| store.rs | 12 ms | 3 ms |

> [!WARNING]
> The cache is emptied when the server restarts.

```rust title="src/store.rs"
fn load(&self) -> Vec<Row> {
    self.rows.clone()
}
```

```mermaid
graph TD
  A --> B
```
"#;

struct Markdown {
    theme: Theme,
}

pub fn markdown(theme: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    let theme = theme.clone();
    cx.new(|_| Markdown { theme }).into()
}

impl Render for Markdown {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .p_6()
            .bg(self.theme.colors.background)
            .text_color(self.theme.colors.foreground)
            .text_size(self.theme.typography.interface_size)
            .child(markdown_view(
                "markdown",
                MARKDOWN,
                MarkdownOptions {
                    cwd: Some("/work/project".to_owned()),
                    ..Default::default()
                },
            ))
    }
}
