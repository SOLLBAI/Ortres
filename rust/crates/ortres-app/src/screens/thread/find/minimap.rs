//! A tick per message of the user beside the timeline (`TimelineMinimap.tsx`).

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::strings;
use crate::screens::thread::timeline::rows::{RowKind, TimelineRow};
use crate::screens::thread::timeline::view::TimelineView;
use crate::ui::{ButtonSize, ButtonVariant, IconButton};

/// How many more messages each step back adds.
const PAGE: usize = 15;
const SPACING: f32 = 8.;
/// Room kept free above and below the ticks.
const MARGIN: f32 = 236.;
const LEAST_HEIGHT: f32 = 64.;
const LEFT: f32 = 12.;
const TICK: (f32, f32) = (24., 2.);
/// The gutter beside the messages from which the ticks always show.
const PERSISTENT_GUTTER: f32 = 48.;
/// The narrowest strip that still gets buttons.
const LEAST_BUTTON_WIDTH: f32 = 14.;
const PREVIEW: (f32, f32) = (32., 320.);
const PREVIEW_CHARS: usize = 300;

// Prompts the team chat writes into a member's session, not what the user typed there.
const TEAM_APP_WRITTEN_PREFIXES: [&str; 11] = [
    "You are @",
    "Message from @",
    "From the team chat",
    "[@",
    "[New replies to you",
    "[Everyone you asked has replied]",
    "[Replies to you in the team chat",
    "[The user stopped this run",
    "[Your task asks you",
    "[Your session was compacted",
    "[Your last run stopped",
];

#[derive(Clone, Debug, PartialEq, Eq)]
struct Tick {
    row: usize,
    user: String,
    /// The last answer of the turn.
    answer: Option<String>,
}

#[derive(Default)]
pub struct Minimap {
    ticks: Vec<Tick>,
    /// Pages the reader asked for beyond the first.
    older_pages: usize,
    /// There are messages before the first tick.
    has_older: bool,
    hovered: Option<usize>,
}

fn preview(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().take(PREVIEW_CHARS).collect();
    words.join(" ").chars().take(PREVIEW_CHARS).collect()
}

/// `deriveTimelineMinimapItems`: the last `most` messages of the user, and whether there are more.
fn ticks(rows: &[TimelineRow], most: usize, is_team: bool) -> (Vec<Tick>, bool) {
    let mut ticks = Vec::new();
    let mut answer = None;
    for (at, row) in rows.iter().enumerate().rev() {
        match &row.kind {
            RowKind::Assistant { text: None } if answer.is_none() && row.first => {
                answer = Some(preview(row.whole_text()));
            }
            RowKind::User { .. } => {
                let text = row.text();
                let start = text.trim_start();
                let answer = answer.take();
                let mut written = TEAM_APP_WRITTEN_PREFIXES.iter();
                if is_team && written.any(|prefix| start.starts_with(prefix)) {
                    continue;
                }
                if ticks.len() == most {
                    return (reversed(ticks), true);
                }
                ticks.push(Tick {
                    row: at,
                    user: preview(text),
                    answer,
                });
            }
            _ => {}
        }
    }
    (reversed(ticks), false)
}

fn reversed(mut ticks: Vec<Tick>) -> Vec<Tick> {
    ticks.reverse();
    ticks
}

/// How long a tick is beside the one under the pointer.
fn scale(distance: Option<usize>) -> f32 {
    match distance {
        Some(0) => 1.,
        Some(1) => 0.667,
        Some(2) => 0.417,
        _ => 0.333,
    }
}

impl Minimap {
    pub fn follow(&mut self, rows: &[TimelineRow], is_team: bool) {
        let before = self.ticks.last().map(|tick| tick.row);
        let most = PAGE * (self.older_pages + 1);
        (self.ticks, self.has_older) = ticks(rows, most, is_team);
        if self.ticks.last().map(|tick| tick.row) != before {
            self.hovered = None;
        }
    }

    /// The tick under the pointer or the keyboard.
    pub fn hovered(&self) -> Option<usize> {
        self.hovered
    }

    /// The tick of the turn at the top of the window.
    fn current(&self, top: usize) -> usize {
        let passed = self.ticks.iter().take_while(|tick| tick.row <= top);
        passed.count().saturating_sub(1)
    }
}

impl TimelineView {
    /// Adds a page of older ticks, which loads older turns when none are left.
    fn show_older_ticks(&mut self, cx: &mut Context<Self>) {
        self.minimap.older_pages += 1;
        if !self.minimap.has_older {
            self.load_earlier(cx);
        }
        self.follow_minimap();
        cx.notify();
    }

    fn jump(&mut self, tick: usize, cx: &mut Context<Self>) {
        if let Some(tick) = self.minimap.ticks.get(tick) {
            self.scroll_to_row(tick.row, cx);
        }
    }

    fn step_turn(&mut self, forward: bool, cx: &mut Context<Self>) {
        let top = self.visible_rows().start;
        let current = self.minimap.current(top);
        let is_at_start = self
            .minimap
            .ticks
            .get(current)
            .is_some_and(|tick| tick.row == top);
        if forward {
            self.jump(current + 1, cx);
        } else if !is_at_start {
            self.jump(current, cx);
        } else if let Some(before) = current.checked_sub(1) {
            self.jump(before, cx);
        } else {
            self.show_older_ticks(cx);
        }
    }

    fn on_minimap_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let last = self.minimap.ticks.len().saturating_sub(1);
        let current = self.minimap.current(self.visible_rows().start);
        let at = self.minimap.hovered.unwrap_or(current);
        let next = match event.keystroke.key.as_str() {
            "up" if at == 0 => {
                self.show_older_ticks(cx);
                Some(0)
            }
            "up" => Some(at - 1),
            "down" => Some((at + 1).min(last)),
            "home" => Some(0),
            "end" => Some(last),
            "enter" => {
                self.jump(at, cx);
                Some(at)
            }
            "escape" => None,
            _ => return,
        };
        self.minimap.hovered = next;
        cx.stop_propagation();
        cx.notify();
    }

    pub(in crate::screens::thread) fn draw_minimap(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let count = self.minimap.ticks.len();
        let window = self.list.viewport_bounds().size;
        if count < 2 || window.width <= px(0.) || self.is_wide {
            return None;
        }
        let theme = self.theme();
        let content = f32::from(theme.sizes.chat_content_max_width);
        let gutter = ((f32::from(window.width) - content) / 2.).max(0.);
        let width = (gutter.floor() - LEFT).clamp(0., 40.);
        if width <= 0. {
            return None;
        }
        let gaps = (count - 1) as f32;
        let most = (f32::from(window.height) - MARGIN).max(LEAST_HEIGHT);
        let spacing = SPACING.min(most / gaps);
        let visible = self.visible_rows();
        let ends = self.minimap.ticks.iter().skip(1).map(|tick| tick.row);
        let ends = ends.chain([usize::MAX]);
        let ticks: Vec<AnyElement> = self
            .minimap
            .ticks
            .iter()
            .zip(ends)
            .enumerate()
            .map(|(at, (tick, end))| {
                let is_shown = tick.row < visible.end && end > visible.start;
                self.tick(at, tick, is_shown, spacing, width, cx)
            })
            .collect();
        let rail = div()
            .id("minimap")
            .role(Role::Navigation)
            .aria_label(strings::USER_MESSAGE)
            .tab_index(0)
            .on_key_down(cx.listener(Self::on_minimap_key))
            .flex()
            .flex_col()
            .items_start()
            .children(ticks);
        let has_buttons = width >= LEAST_BUTTON_WIDTH;
        let strip = div().relative().child(rail).when(has_buttons, |this| {
            this.child(self.turn_button(false, cx))
                .child(self.turn_button(true, cx))
        });
        let column = div()
            .absolute()
            .left_0()
            .top_0()
            .bottom_0()
            .pl(px(LEFT))
            .flex()
            .flex_col()
            .items_start()
            .justify_center()
            .when(gutter < PERSISTENT_GUTTER, |this| {
                this.opacity(0.)
                    .hover(|style| style.opacity(1.))
                    .in_focus(|style| style.opacity(1.))
            })
            .child(strip)
            .children(self.preview(spacing));
        Some(column.into_any_element())
    }

    /// Above or below the ticks, and seen only under the pointer or with the keyboard.
    fn turn_button(&self, forward: bool, cx: &mut Context<Self>) -> AnyElement {
        let (name, label, icon) = if forward {
            ("next-turn", strings::NEXT_TURN, IconName::ChevronDown)
        } else {
            ("previous-turn", strings::PREVIOUS_TURN, IconName::ChevronUp)
        };
        let button = IconButton::new(name, icon)
            .label(label)
            .tooltip(label)
            .variant(ButtonVariant::GhostMuted)
            .size(ButtonSize::IconMicro)
            .on_click(cx.listener(move |this, _, _, cx| this.step_turn(forward, cx)));
        let place = div()
            .id(SharedString::from(format!("{name}-place")))
            .absolute()
            .left(px(-6.))
            .opacity(0.)
            .hover(|style| style.opacity(1.))
            .in_focus(|style| style.opacity(1.));
        let place = if forward {
            place.top(relative(1.)).mt(px(6.))
        } else {
            place.bottom(relative(1.)).mb(px(6.))
        };
        place.child(button).into_any_element()
    }

    fn tick(
        &self,
        at: usize,
        tick: &Tick,
        is_shown: bool,
        spacing: f32,
        width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = self.theme().colors;
        let hovered = self.minimap.hovered;
        let scale = scale(hovered.map(|hovered| hovered.abs_diff(at)));
        let color = if is_shown {
            colors.foreground.opacity(0.55)
        } else if hovered == Some(at) {
            colors.muted_foreground.opacity(0.6)
        } else {
            colors.muted_foreground.opacity(0.25)
        };
        div()
            .id(("minimap-tick", at))
            .role(Role::Button)
            .aria_label(strings::jump(user_text(tick)))
            .cursor_pointer()
            .h(px(spacing))
            .w(px(width))
            .flex()
            .items_center()
            .child(
                div()
                    .w(px(TICK.0 * scale).min(px(width)))
                    .h(px(TICK.1))
                    .rounded_full()
                    .bg(color),
            )
            .on_hover(cx.listener(move |this, is_hovered: &bool, _, cx| {
                if *is_hovered {
                    this.minimap.hovered = Some(at);
                } else if this.minimap.hovered == Some(at) {
                    this.minimap.hovered = None;
                }
                cx.notify();
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.jump(at, cx);
                // The oldest tick is also the way to the ones before it.
                if at == 0 && (this.minimap.has_older || this.has_older_turns()) {
                    this.show_older_ticks(cx);
                }
            }))
            .into_any_element()
    }

    /// The message and its answer, beside the tick under the pointer.
    fn preview(&self, spacing: f32) -> Option<AnyElement> {
        let at = self.minimap.hovered?;
        let tick = self.minimap.ticks.get(at)?;
        let theme = self.theme();
        let colors = theme.colors;
        let middle = f32::from(self.list.viewport_bounds().size.height) / 2.;
        let from_middle = (at as f32 - (self.minimap.ticks.len() - 1) as f32 / 2.) * spacing;
        let answer = tick.answer.clone().filter(|answer| !answer.is_empty());
        let card = div()
            .absolute()
            .left(px(PREVIEW.0 + LEFT))
            .top(px((middle + from_middle - SPACING * 3.).max(0.)))
            .w(px(PREVIEW.1))
            .p_3()
            .flex()
            .flex_col()
            .gap_1()
            .rounded(theme.sizes.radius_xl)
            .border_1()
            .border_color(colors.border)
            .bg(colors.popover)
            .text_color(colors.popover_foreground)
            .text_sm()
            .line_height(px(20.))
            .shadow_xl()
            .child(
                div()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(user_text(tick).to_owned()),
            )
            .children(answer.map(|answer| {
                div()
                    .line_clamp(3)
                    .text_ellipsis()
                    .text_color(colors.muted_foreground)
                    .child(answer)
            }));
        Some(card.into_any_element())
    }

    fn theme(&self) -> Rc<crate::theme::Theme> {
        Rc::clone(&self.theme)
    }
}

fn user_text(tick: &Tick) -> &str {
    if tick.user.is_empty() {
        strings::USER_MESSAGE
    } else {
        &tick.user
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use serde_json::json;

    use super::*;
    use crate::screens::thread::timeline::recorded;

    #[test]
    fn has_a_tick_for_each_message_of_the_user_with_its_last_answer() {
        let items = (0..40)
            .flat_map(|turn| {
                let run = format!("r{turn}");
                [
                    json!({"id": format!("u{turn}"), "type": "user_message", "runId": run,
                        "status": "completed", "text": format!("Question {turn}")}),
                    json!({"id": format!("a{turn}"), "type": "assistant_message", "runId": run,
                        "status": "completed", "text": format!("First {turn}")}),
                    json!({"id": format!("b{turn}"), "type": "assistant_message", "runId": run,
                        "status": "completed", "text": format!("Answer {turn}")}),
                ]
            })
            .collect();
        let rows = recorded::rows(items);
        let (shown, has_older) = ticks(&rows, PAGE, false);
        assert!(has_older);
        assert_eq!(shown.len(), PAGE);
        assert_eq!(shown[0].user, "Question 25");
        assert_eq!(shown[0].answer.as_deref(), Some("Answer 25"));
        assert_eq!(rows[shown[14].row].text(), "Question 39");
        let (all, has_older) = ticks(&rows, 100, false);
        assert_eq!((all.len(), has_older), (40, false));
    }

    #[test]
    fn leaves_out_what_the_team_chat_wrote() {
        let user = |id: &str, text: &str| {
            json!({"id": id, "type": "user_message", "runId": id, "status": "completed",
                "text": text})
        };
        let rows = recorded::rows(vec![
            user("u1", "You are @builder of the team"),
            user("u2", "Build it"),
        ]);
        assert_eq!(ticks(&rows, PAGE, false).0.len(), 2);
        let team = ticks(&rows, PAGE, true).0;
        assert_eq!(team.len(), 1);
        assert_eq!(team[0].user, "Build it");
    }
}
