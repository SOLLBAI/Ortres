//! Where a settings search result leads, as `SettingsSearchTargetProvider` of the web app: the
//! row or section of that name is scrolled to the middle and marked for a moment. The rows and
//! sections of `ui/settings.rs` follow it by themselves. A page only asks [`wants`] to open a
//! part that hides its row.

use std::collections::HashSet;
use std::time::Duration;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;

/// How long a row has to turn up, such as after the server's answer.
const WAIT: Duration = Duration::from_secs(10);
const SHOWN: Duration = Duration::from_secs(2);

/// Targets the web app gives an id that the native row or section does not have.
const NATIVE: &[(&str, &str)] = &[
    ("agent-history-import", "storage-history"),
    ("browser", "browser-profiles-row"),
    ("browser-default-appearance", "browser-appearance-row"),
    ("browser-default-viewport", "browser-viewport-row"),
    ("browser-default-zoom", "browser-zoom-row"),
    ("code-font", "fontSizeCode"),
    ("default-model", "defaultModelSelection"),
    ("hide-whitespace-changes", "diffIgnoreWhitespace"),
    ("project-overview", "projects-overview"),
    ("provider-update-checks", "storage-provider-checks"),
    ("providers", "detected-harnesses"),
    ("quit-confirmation", "row-confirmQuit"),
    ("simlock-hosts", "simlockDeviceHostsEnabled"),
    ("skills-and-mcp", "skills"),
    ("source-control", "version-control"),
    ("source-control-host-bitbucket", "source-control-providers"),
    ("source-control-host-gitcafe", "source-control-providers"),
    ("source-control-host-github", "source-control-providers"),
    (
        "source-control-host-tanstack-source",
        "source-control-providers",
    ),
    ("speech-correction-word", "voice-cue-row"),
    ("speech-hardware", "voice-hardware-row"),
    ("speech-language", "voice-language-row"),
    ("speech-models", "voice-models-row"),
    ("speech-post-processing-model", "voice-cleanup-model-row"),
    ("speech-project-dictionary", "voice-project-words-row"),
];

/// The folds of `fields::advanced`, and the results that lie in each.
const FOLDS: &[(&str, &[&str])] = &[
    ("appearance-advanced-typography", &["separate-fonts"]),
    ("appearance-advanced-interface", &["composer-context"]),
    ("advanced", &["skills-in-slash-menu"]),
    ("worktrees-advanced", &["worktree-submodules"]),
    (
        "writing-advanced",
        &[
            "follow-change-request-templates",
            "source-control-writer-model",
        ],
    ),
];

#[derive(Default)]
struct Target {
    /// The name in the address, after `#`; empty without a search.
    id: SharedString,
    /// What the search calls it, which is the title of its row.
    title: SharedString,
    /// The element that was found.
    found: Option<SharedString>,
    opened: HashSet<&'static str>,
    turn: u64,
}

impl Global for Target {}

impl Target {
    fn is(&self, element: &str, title: &str) -> bool {
        match &self.found {
            Some(found) => found == element,
            None => {
                !self.id.is_empty()
                    && (self.id == element
                        || self.title.eq_ignore_ascii_case(title)
                        || NATIVE
                            .iter()
                            .any(|(web, native)| self.id == *web && *native == element))
            }
        }
    }
}

/// Leads to `id`; an empty one forgets the last result. The same one twice starts over.
pub fn seek(id: &str, title: Option<&str>, cx: &mut App) {
    if id.is_empty() && !cx.has_global::<Target>() {
        return;
    }
    let target = cx.default_global::<Target>();
    target.id = id.to_owned().into();
    target.title = title.unwrap_or_default().to_owned().into();
    target.found = None;
    target.opened.clear();
    forget_after(WAIT, cx);
}

fn forget_after(wait: Duration, cx: &mut App) {
    let target = cx.default_global::<Target>();
    target.turn += 1;
    let turn = target.turn;
    cx.spawn(async move |cx| {
        cx.background_executor().timer(wait).await;
        cx.update(|cx| {
            let target = cx.default_global::<Target>();
            if target.turn == turn {
                target.id = SharedString::default();
                target.found = None;
                cx.refresh_windows();
            }
        });
    })
    .detach();
}

/// Whether the search leads to one of `ids`.
pub fn wants(ids: &[&str], cx: &App) -> bool {
    let target = cx.try_global::<Target>();
    target.is_some_and(|target| ids.iter().any(|id| target.id == *id))
}

/// Whether the fold of `fields::advanced` has to open for the search, which it says once.
pub fn opens(fold: &str, cx: &mut App) -> bool {
    let Some((fold, ids)) = FOLDS.iter().find(|(id, _)| *id == fold) else {
        return false;
    };
    wants(ids, cx) && cx.default_global::<Target>().opened.insert(fold)
}

/// The element the search found, once it has been drawn.
pub fn found(cx: &App) -> Option<SharedString> {
    cx.try_global::<Target>()?.found.clone()
}

/// `child`, or `child` marked and scrolled to when the search leads to it.
pub fn mark(child: AnyElement, element: &SharedString, title: &str, cx: &App) -> AnyElement {
    if !cx
        .try_global::<Target>()
        .is_some_and(|target| target.is(element, title))
    {
        return child;
    }
    let element = element.clone();
    let paint = canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| {
            let target = cx.default_global::<Target>();
            match &target.found {
                Some(found) if *found != element => return,
                Some(_) => {}
                None => {
                    target.found = Some(element.clone());
                    scroll_to(bounds, window, cx);
                    forget_after(SHOWN, cx);
                }
            }
            window.paint_quad(fill(bounds, cx.theme().primary.opacity(0.12)));
        },
    );
    div()
        .relative()
        .w_full()
        .child(child)
        .child(paint.absolute().top_0().left_0().size_full())
        .into_any_element()
}

/// Scrolls whatever holds `bounds` so that it lies in the middle, or starts at the top when it
/// is taller than the page. The pages keep their own scroll, so it is turned like a wheel.
fn scroll_to(bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    let view = window.content_mask().bounds;
    let by = if bounds.size.height < view.size.height {
        view.center().y - bounds.center().y
    } else {
        view.top() - bounds.top()
    };
    let turn = ScrollEvent {
        position: point(bounds.left() + px(1.), view.center().y),
        delta: ScrollDelta::Pixels(point(px(0.), by)),
        ..ScrollEvent::default()
    };
    window.defer(cx, move |window, cx| {
        window.dispatch_event(PlatformInput::Scroll(turn), cx);
    });
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;
    use crate::ui::SettingsRow;

    struct Tall(ScrollHandle);

    impl Render for Tall {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let rows = (0..60).map(|at| {
                let row = SettingsRow::new(format!("row-{at}"), format!("Row {at}"));
                div().h(px(100.)).flex_none().child(row)
            });
            div()
                .id("tall")
                .h(px(400.))
                .flex()
                .flex_col()
                .overflow_y_scroll()
                .track_scroll(&self.0)
                .children(rows)
        }
    }

    #[gpui_kit::test]
    fn the_result_is_scrolled_to_every_time_and_forgotten(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let handle = ScrollHandle::new();
        let (_, window) = cx.add_window_view(|_, _| Tall(handle.clone()));
        window.run_until_parked();
        for _ in 0..2 {
            handle.set_offset(point(px(0.), px(0.)));
            window.update(|window, cx| {
                seek("row-unknown", Some("Row 30"), cx);
                window.refresh();
            });
            window.run_until_parked();
            let offset = handle.offset().y;
            // The thirty-first row starts 3000px down and the page is 400px tall.
            assert!(offset < px(-2700.) && offset > px(-3000.), "{offset:?}");
            window.update(|_, cx| assert_eq!(found(cx).as_deref(), Some("row-30")));
        }
        window.executor().advance_clock(SHOWN);
        window.run_until_parked();
        window.update(|_, cx| assert!(found(cx).is_none() && !wants(&["row-unknown"], cx)));
    }

    #[gpui_kit::test]
    fn a_fold_opens_once_for_a_result_inside_it(cx: &mut TestAppContext) {
        cx.update(|cx| {
            seek("worktree-submodules", None, cx);
            assert!(!opens("advanced", cx));
            assert!(opens("worktrees-advanced", cx));
            assert!(
                !opens("worktrees-advanced", cx),
                "a second turn would close it"
            );
        });
    }
}
