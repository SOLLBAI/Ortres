//! Shared controls for the native Ortres app.
//!
//! Each control follows its web counterpart in `apps/web/src/components/ui` and takes its colours,
//! radii and type from the `theme::Theme` tokens that `theme::apply_to_gpui_kit` installs for
//! gpui-kit. No control picks colours or fonts of its own.

pub mod alert;
pub mod assets;
pub mod badge;
pub mod behind;
pub mod brand;
mod brand_marks;
pub mod button;
pub mod choice;
pub mod closing_positioner;
pub mod combobox;
pub mod control;
pub mod dialog;
pub mod empty;
pub mod input;
pub mod list;
pub mod loading;
pub mod markdown;
pub mod menu;
pub mod select;
pub mod settings;
pub mod settings_target;
pub mod switch;
pub mod tabs;
#[cfg(test)]
pub mod test_server;
pub mod toast;
pub mod tooltip;

pub use alert::{Alert, AlertSurface, AlertVariant, Failed};
pub use assets::{Assets, gitlab_icon, slack_icon, snap_shot_icon, stop_icon};
pub use badge::{Badge, BadgeSize, BadgeVariant};
pub use brand::BrandIcon;
pub use button::{
    Button, ButtonSize, ButtonVariant, IconButton, InlineButton, InlineButtonTone,
    InlineTouchTarget,
};
pub use choice::{ActionMenu, Choice};
pub use closing_positioner::{ClosingPositioner, PopupAlign, PopupPlacement, PopupSide};
pub use combobox::{
    Combobox, ComboboxClear, ComboboxEmpty, ComboboxInput, ComboboxItem, ComboboxList,
    ComboboxOption, ComboboxPopup, ComboboxSearchInput, ComboboxSize, ComboboxState,
    ComboboxStatus, ComboboxTrigger, combobox_filter, use_combobox_filter,
};
pub use control::Control;
pub use dialog::{
    AlertDialog, Dialog, DialogAction, DialogFooter, DialogFooterVariant, DialogHeader,
    DialogPanel, DialogTitleSize, DialogVariant,
};
pub use empty::{Empty, EmptyMediaVariant, EmptySize};
pub use input::{DraftInput, InputField, InputFont, InputSize, TextareaField};
/// The least height of a `gpui::list`. The engine panics while it paints one without any height,
/// as in a window made very small.
pub const LEAST_LIST_HEIGHT: gpui_kit::Pixels = gpui_kit::px(1.);

pub use list::{DiscoveryList, DiscoveryListRow, List, ListRow, RowClickHandler};
pub use loading::{Skeleton, SkeletonShape, Spinner, SpinnerSize, SpinnerTone};
pub use menu::{
    Menu, MenuCheckboxItem, MenuCheckboxVariant, MenuDensity, MenuGroup, MenuGroupLabel, MenuItem,
    MenuItemDetail, MenuItemLabel, MenuItemVariant, MenuPopup, MenuPopupState, MenuRadioGroup,
    MenuRadioItem, MenuRadioItemIndicator, MenuSearchInput, MenuSeparator, MenuShortcut, MenuSub,
    MenuSubPopup, MenuSubTrigger, MenuTrigger, MenuWidth,
};
pub use select::{Select, SelectOption, SelectSize};
pub use settings::{
    FoldedSettingsSection, InheritanceState, PolicyTooltip, SettingResetButton, SettingsGroup,
    SettingsGroupVariant, SettingsPageContainer, SettingsRow, SettingsSection,
    SettingsSectionVariant, SettingsUnavailableGroup,
};
pub use switch::{Switch, SwitchSize};
pub use tabs::{SegmentedTab, SegmentedTabs, TabItem, Tabs};
pub use toast::{
    Toast, ToastAction, ToastData, ToastLayout, ToastManager, ToastPosition, ToastStack, ToastType,
    layout_stack, should_hide_collapsed_content, should_show_for_thread,
};
pub use tooltip::{Tooltip, TooltipSide, TooltipVariant};

/// Words in the middle of a place. A bare text in a centred flex box takes the width of its one
/// line and runs over its neighbours; this one wraps inside the box.
pub fn centered_words(text: impl Into<gpui_kit::SharedString>) -> gpui_kit::Div {
    use gpui_kit::{ParentElement as _, Styled as _};
    gpui_kit::div()
        .w_full()
        .min_w_0()
        .text_center()
        .child(text.into())
}

#[cfg(test)]
mod tests {
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::*;

    use super::centered_words;

    struct Narrow;

    impl Render for Narrow {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let error = "Failed to fetch remote environment endpoint ".repeat(8);
            let words = centered_words(error).id("words").test_support();
            div().w(px(200.)).flex().justify_center().child(words)
        }
    }

    #[gpui_kit::test]
    fn a_long_error_wraps_inside_a_narrow_place(cx: &mut TestAppContext) {
        let (_, window) = cx.add_window_view(|_, _| Narrow);
        window.update(|window, cx| {
            window.render_frame(cx);
            let bounds = window.find("words").bounds();
            assert!(bounds.left() >= px(0.), "{bounds:?}");
            assert!(bounds.right() <= px(200.), "{bounds:?}");
            assert!(bounds.size.height > px(40.), "{bounds:?}");
        });
    }
}
