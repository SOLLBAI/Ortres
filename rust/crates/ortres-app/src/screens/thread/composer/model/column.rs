//! What stands beside and below the list of models, from `ComposerModelEffort.tsx`, and the keys
//! of the whole picker.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::options::Control;
use super::state::RUNTIME_MODES;
use super::strings as copy;
use super::view::Line;
use crate::screens::thread::composer::popup::{Choice, Edge, PopupKind, anchored, floating, step};
use crate::screens::thread::composer::state::Composer;
use crate::theme::Theme;
use crate::ui::{SegmentedTab, SegmentedTabs, Switch, SwitchSize, Tooltip, TooltipSide};

const NESTED: &str = "model-option-list";

/// The controls in the column: the effort, then the rest.
struct Column {
    effort: Option<Control>,
    others: Vec<Control>,
}

impl Column {
    /// The rows that the effort takes. A switch is spelled out as "On" and "Off".
    fn effort_rows(&self) -> usize {
        match &self.effort {
            Some(effort) if effort.is_switch() => 2,
            Some(effort) => effort.levels.len(),
            None => 0,
        }
    }

    fn rows(&self) -> usize {
        self.effort_rows() + self.others.len()
    }
}

struct Level {
    label: String,
    tip: Option<String>,
    is_selected: bool,
    is_default: bool,
}

fn effort_levels(effort: &Control) -> Vec<Level> {
    if effort.is_switch() {
        let level = |label: &str, is_selected| Level {
            label: label.to_owned(),
            tip: None,
            is_selected,
            is_default: false,
        };
        return vec![
            level(copy::ON, effort.is_on()),
            level(copy::OFF, !effort.is_on()),
        ];
    }
    let current = effort.current_level();
    let levels = effort
        .levels
        .iter()
        .enumerate()
        .map(|(index, level)| Level {
            label: level.label.clone(),
            tip: level.description.clone(),
            is_selected: current == Some(index),
            is_default: level.is_default,
        });
    levels.collect()
}

impl Composer {
    fn column(&self, cx: &App) -> Column {
        let effort = self.effort(cx);
        let mut others = self.controls(cx);
        others.retain(|control| {
            !control.is_speed() && effort.as_ref().is_none_or(|effort| effort.id != control.id)
        });
        Column { effort, others }
    }

    /// Does what `key` means where the picker has the keyboard. Other keys go to the search.
    pub(super) fn picker_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(popup) = &self.popup else {
            return;
        };
        let is_handled = if let Some((kind, shown)) = popup.nested.clone() {
            self.nested_key(key, &kind, shown, window, cx)
        } else if let Some(row) = popup.column {
            self.column_key(key, row, window, cx)
        } else {
            self.list_key(key, window, cx)
        };
        if is_handled {
            window.prevent_default();
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn list_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match key {
            "escape" => self.close_popup(window, cx),
            "up" => self.move_line(false, cx),
            "down" => self.move_line(true, cx),
            "tab" => self.turn_tab(true, cx),
            "shift-tab" => self.turn_tab(false, cx),
            "enter" => {
                let lines = self.model_lines(cx);
                if let Some(index) = self.highlighted_line(&lines) {
                    self.pick_line(index, window, cx);
                }
            }
            "right" => return self.enter_column(window, cx),
            _ => return false,
        }
        true
    }

    /// Goes from the end of the search to the effort of the highlighted model.
    fn enter_column(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let search = self.popup.as_ref().and_then(|popup| popup.search.as_ref());
        let is_at_end = search.is_none_or(|search| {
            let search = search.read(cx);
            search.selected_range().start == search.value().len()
        });
        if !is_at_end {
            return false;
        }
        let lines = self.model_lines(cx);
        let highlighted = self.highlighted_line(&lines).map(|index| &lines[index]);
        if let Some(Line::Model {
            instance_id,
            slug,
            unavailable: None,
            ..
        }) = highlighted
        {
            self.choose_model(instance_id, slug, window, cx);
        }
        let column = self.column(cx);
        let effort = column.effort.as_ref().map(effort_levels);
        let current = effort.and_then(|levels| levels.iter().position(|level| level.is_selected));
        if let Some(popup) = &mut self.popup {
            popup.column = (column.rows() > 0).then_some(current.unwrap_or_default());
        }
        true
    }

    fn column_key(
        &mut self,
        key: &str,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let column = self.column(cx);
        let next = match key {
            "escape" => {
                self.close_popup(window, cx);
                return true;
            }
            "enter" => {
                self.act_on_row(row, window, cx);
                return true;
            }
            "right" => {
                let other = row.checked_sub(column.effort_rows());
                let other = other.and_then(|index| column.others.get(index));
                if other.is_some_and(|other| !other.is_switch()) {
                    self.act_on_row(row, window, cx);
                }
                return true;
            }
            "up" => Some(row.saturating_sub(1)),
            "down" => Some((row + 1).min(column.rows().saturating_sub(1))),
            "left" | "tab" | "shift-tab" => None,
            _ => return false,
        };
        if let Some(popup) = &mut self.popup {
            popup.column = next;
        }
        true
    }

    fn nested_key(
        &mut self,
        key: &str,
        kind: &PopupKind,
        shown: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let is_modes = *kind == PopupKind::Permissions;
        let count = if is_modes {
            self.offered_modes(cx).len()
        } else {
            self.nested_control(cx)
                .map_or(0, |control| control.levels.len())
        };
        let next = match key {
            "up" | "left" if is_modes => Some(shown.saturating_sub(1)),
            "down" | "right" if is_modes => Some((shown + 1).min(count.saturating_sub(1))),
            "up" | "down" => step(key, shown, count),
            "escape" | "left" => None,
            "enter" if is_modes => {
                self.pick_mode(shown, window, cx);
                return true;
            }
            "enter" => {
                self.pick_nested(shown, window, cx);
                return true;
            }
            _ => return false,
        };
        if let Some(popup) = &mut self.popup {
            popup.nested = next.map(|next| (kind.clone(), next));
        }
        true
    }

    /// What a click on this row of the column does.
    fn act_on_row(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let mut column = self.column(cx);
        let effort_rows = column.effort_rows();
        if row < effort_rows {
            if let Some(effort) = column.effort {
                let value = match effort.levels.get(row) {
                    Some(level) => json!(level.id),
                    None => Value::Bool(row == 0),
                };
                self.pick_option_value(&effort.id, value, window, cx);
            }
            return;
        }
        if row - effort_rows >= column.others.len() {
            return;
        }
        let other = column.others.swap_remove(row - effort_rows);
        if other.is_switch() {
            self.pick_option_value(&other.id, Value::Bool(!other.is_on()), window, cx);
        } else {
            let current = other.current_level().unwrap_or_default();
            self.toggle_nested(PopupKind::ModelOption(other.id), current, cx);
        }
    }

    /// The option whose levels hang beside the column.
    fn nested_control(&self, cx: &App) -> Option<Control> {
        let (kind, _) = self.popup.as_ref()?.nested.as_ref()?;
        let PopupKind::ModelOption(id) = kind else {
            return None;
        };
        let mut controls = self.controls(cx).into_iter();
        controls.find(|control| control.id == *id)
    }

    fn pick_nested(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(control) = self.nested_control(cx)
            && let Some(level) = control.levels.get(index)
        {
            self.pick_option_value(&control.id, json!(level.id), window, cx);
        }
        if let Some(popup) = &mut self.popup {
            popup.nested = None;
        }
        cx.notify();
    }

    /// `ComposerEffortColumn`: the effort of the current model, and its other options.
    pub(super) fn effort_column(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::installed(cx);
        let colors = theme.colors;
        let line = colors.border.opacity(0.7);
        let column = self.column(cx);
        let title = match &column.effort {
            Some(effort) => effort.label.clone(),
            None if !column.others.is_empty() => copy::OPTIONS.to_owned(),
            None => copy::EFFORT.to_owned(),
        };
        let highlighted = self.popup.as_ref().and_then(|popup| popup.column);
        let effort_rows = column.effort_rows();
        let levels = column.effort.as_ref().map(effort_levels);
        let levels = levels
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(row, level)| self.level_row(row, level, highlighted == Some(row), cx));
        let levels: Vec<AnyElement> = levels.collect();
        let others = column.others.iter().enumerate().map(|(index, control)| {
            let row = effort_rows + index;
            self.option_row(row, control, highlighted == Some(row), cx)
        });
        let others: Vec<AnyElement> = others.collect();
        let has_levels = !levels.is_empty();
        div()
            .h_full()
            .flex()
            .flex_col()
            .child(
                div().flex_none().px_3().pt(px(9.)).child(
                    div()
                        .h(px(33.))
                        .pb(px(6.))
                        .flex()
                        .items_center()
                        .gap_2()
                        .border_b_1()
                        .border_color(line)
                        .text_sm()
                        .text_color(colors.muted_foreground)
                        .child(div().flex_none().child(title))
                        .child(
                            div()
                                .ml_auto()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .children(self.model_name(cx)),
                        ),
                ),
            )
            .child(
                div()
                    .id("model-effort")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_2()
                    .pt(px(10.))
                    .pb(px(6.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .when(column.rows() == 0, |list| {
                        list.child(
                            div()
                                .h(px(32.))
                                .px_2()
                                .flex()
                                .items_center()
                                .text_sm()
                                .text_color(colors.muted_foreground)
                                .child(copy::NO_EFFORT),
                        )
                    })
                    .children(levels)
                    .when(!others.is_empty(), |list| {
                        list.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .when(has_levels, |rest| {
                                    rest.mt_1().pt_1().border_t_1().border_color(line)
                                })
                                .children(others),
                        )
                    }),
            )
            .into_any_element()
    }

    fn row(&self, index: usize, is_highlighted: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = Theme::installed(cx);
        let over = theme.colors.foreground.opacity(0.09);
        div()
            .id(("model-effort-row", index))
            .relative()
            .flex_none()
            .w_full()
            .min_h(px(32.))
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .rounded(theme.sizes.radius_sm)
            .text_sm()
            .cursor_pointer()
            .when(is_highlighted, |row| row.bg(over))
            .hover(|row| row.bg(over))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.act_on_row(index, window, cx);
            }))
    }

    fn level_row(
        &self,
        index: usize,
        level: Level,
        is_highlighted: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = Theme::installed(cx).colors.muted_foreground;
        self.row(index, is_highlighted, cx)
            .role(Role::RadioButton)
            .aria_label(level.label.clone())
            .aria_selected(level.is_selected)
            .when_some(level.tip, |row, tip| {
                row.tooltip(move |window, cx| {
                    let tip = Tooltip::new(tip.clone()).side(TooltipSide::Right);
                    tip.build(window, cx)
                })
            })
            .child(div().flex_1().min_w_0().truncate().child(level.label))
            .map(|row| {
                if level.is_selected {
                    row.child(Icon::new(IconName::Check).size(px(14.)))
                } else if level.is_default {
                    row.child(
                        div()
                            .text_xs()
                            .text_color(muted.opacity(0.7))
                            .child(copy::DEFAULT),
                    )
                } else {
                    row
                }
            })
            .into_any_element()
    }

    /// An option besides the effort: a switch, or a list that opens beside the column.
    fn option_row(
        &self,
        index: usize,
        control: &Control,
        is_highlighted: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = Theme::installed(cx).colors.muted_foreground;
        let is_on = control.is_on();
        let value = match control.current() {
            _ if !control.is_switch() => control.current().unwrap_or_default(),
            _ if is_on => copy::ON,
            _ => copy::OFF,
        };
        let row = self
            .row(index, is_highlighted, cx)
            .role(if control.is_switch() {
                Role::Switch
            } else {
                Role::Button
            })
            .aria_label(format!("{}: {value}", control.label))
            .py_1()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(muted)
                            .child(control.label.clone()),
                    )
                    .child(div().truncate().child(value.to_owned())),
            );
        if control.is_switch() {
            // The row takes the click.
            let switch = Switch::new(format!("model-option-{}", control.id))
                .aria_label(control.label.clone())
                .size(SwitchSize::Sm)
                .checked(is_on);
            return row.child(switch).into_any_element();
        }
        let nested = self
            .popup
            .as_ref()
            .and_then(|popup| popup.nested.as_ref())
            .filter(|(kind, _)| matches!(kind, PopupKind::ModelOption(id) if *id == control.id));
        let menu = nested.map(|(_, shown)| {
            let current = control.current_level();
            let choices = control.levels.iter().enumerate().map(|(index, level)| {
                let choice = Choice::new(level.label.clone()).checked(current == Some(index));
                match &level.description {
                    Some(description) => choice.tip(description.clone()),
                    None => choice,
                }
            });
            let rows = self.choice_rows(NESTED, choices.collect(), *shown, Self::pick_nested, cx);
            let menu = self.nested_frame(div().id(NESTED).role(Role::Menu).child(rows), cx);
            div()
                .absolute()
                .top_0()
                .right(px(-14.))
                .child(floating(Anchor::TopLeft, menu))
        });
        row.child(
            Icon::new(IconName::ChevronRight)
                .size(px(14.))
                .text_color(muted),
        )
        .children(menu)
        .into_any_element()
    }

    /// `ComposerPickerFooter`: how fast the model answers, and the permissions.
    pub(super) fn picker_footer(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::installed(cx);
        let (colors, sizes) = (theme.colors, theme.sizes);
        let controls = self.controls(cx);
        let find = |id: &str| controls.iter().find(|control| control.id == id);
        let speed = find("serviceTier").or_else(|| find("fastMode"));
        let speed = speed.map(|control| {
            let tabs = if control.is_switch() {
                vec![
                    SegmentedTab::new("standard", copy::STANDARD),
                    SegmentedTab::new("fast", copy::FAST),
                ]
            } else {
                let levels = control.levels.iter();
                levels
                    .map(|level| SegmentedTab::new(level.id.clone(), level.label.clone()))
                    .collect()
            };
            let value = match control.current_level() {
                Some(level) => control.levels[level].id.clone(),
                None if control.is_on() => "fast".to_owned(),
                None => "standard".to_owned(),
            };
            let (id, is_switch) = (control.id.clone(), control.is_switch());
            SegmentedTabs::new("model-speed", tabs, value)
                .fit(true)
                .aria_label(control.label.clone())
                .on_change(cx.listener(move |this, picked: &str, window, cx| {
                    let value = if is_switch {
                        Value::Bool(picked == "fast")
                    } else {
                        json!(picked)
                    };
                    this.pick_option_value(&id, value, window, cx);
                }))
        });
        let ultracode = find("ultracode").map(|control| {
            let is_on = control.is_on();
            div()
                .id("model-ultracode")
                .role(Role::Button)
                .aria_label(control.label.clone())
                .aria_selected(is_on)
                .h(px(28.))
                .p(px(2.))
                .flex()
                .rounded(sizes.radius_lg)
                .bg(colors.input.opacity(0.4))
                .cursor_pointer()
                .hover(|button| button.text_color(colors.foreground))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.pick_option_value("ultracode", Value::Bool(!is_on), window, cx);
                }))
                .child(
                    div()
                        .px_2()
                        .flex()
                        .items_center()
                        .gap_1()
                        .rounded(sizes.radius_md)
                        .when(is_on, |label| {
                            label
                                .bg(colors.input.opacity(0.72))
                                .text_color(colors.foreground)
                        })
                        .child(Icon::new(IconName::Workflow).size(px(12.)))
                        .child(control.label.clone()),
                )
        });
        let mode = self.runtime_mode(cx);
        let shown = RUNTIME_MODES.iter().find(|(id, ..)| *id == mode);
        let nested = self.popup.as_ref().and_then(|popup| popup.nested.as_ref());
        let open = nested.filter(|(kind, _)| *kind == PopupKind::Permissions);
        let menu = open.map(|(_, highlighted)| {
            let section = self.permissions(*highlighted, cx);
            self.nested_frame(section, cx).into_any_element()
        });
        let is_open = menu.is_some();
        let permissions = shown.map(|(_, label, _, icon)| {
            let over = colors.foreground.opacity(0.09);
            let button = div()
                .id("model-permissions")
                .role(Role::Button)
                .aria_label(format!("{}: {label}", copy::PERMISSIONS))
                .h(px(28.))
                .px_2()
                .flex()
                .items_center()
                .gap(px(6.))
                .rounded(sizes.radius_md)
                .cursor_pointer()
                .when(is_open, |button| {
                    button.bg(over).text_color(colors.foreground)
                })
                .hover(|button| button.bg(over).text_color(colors.foreground))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    let current = this.mode_index(cx);
                    this.toggle_nested(PopupKind::Permissions, current, cx);
                }))
                .child(Icon::new(*icon).size(px(14.)))
                .child(*label)
                .child(Icon::new(IconName::ChevronUp).size(px(12.)));
            anchored(button, Edge::Right, menu).ml_auto()
        });
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(colors.border.opacity(0.7))
            .bg(colors.muted.opacity(0.4))
            .text_xs()
            .text_color(colors.muted_foreground)
            .children(speed)
            .children(ultracode)
            .children(permissions)
            .into_any_element()
    }
}
