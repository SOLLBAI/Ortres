//! What the lists of pull requests and of issues share: the page around them, their menus, the
//! filters and their chips, the line of a row, and the panel beside the list.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants};
use gpui_kit::component::menu::{DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use serde_json::Value;

use super::model::Count;
use super::strings as copy;
use crate::live::Live;
use crate::screens::pull_requests::detail::label_color;
use crate::screens::pull_requests::detail::model::{Actor, Label};
use crate::screens::pull_requests::detail::parts::{avatar, hinted, icon};
use crate::theme::Theme;
use crate::ui::{
    Button, ButtonSize, ButtonVariant, IconButton, Skeleton, Spinner, SpinnerSize, TabItem, Tabs,
};

/// `max-w-6xl`, the width the web page lets a list grow to.
const PAGE_WIDTH: f32 = 1152.;
const MENU_HEIGHT: f32 = 360.;

#[derive(Clone)]
pub struct Choice {
    pub value: String,
    pub label: String,
    pub icon: AssetIcon,
}

impl Choice {
    pub fn new(value: impl Into<String>, label: impl Into<String>, icon: AssetIcon) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            icon,
        }
    }
}

pub type Pick = Rc<dyn Fn(&str, &mut Window, &mut App)>;

fn choice_items(
    mut menu: PopupMenu,
    choices: &[Choice],
    values: &[String],
    pick: &Pick,
) -> PopupMenu {
    for choice in choices {
        let (pick, chosen) = (pick.clone(), choice.value.clone());
        menu = menu.item(
            PopupMenuItem::new(choice.label.clone())
                .icon(choice.icon)
                .checked(values.contains(&choice.value))
                .on_click(move |_, window, cx| pick(&chosen, window, cx)),
        );
    }
    menu
}

/// One filter: a line of the menu that opens its choices, with the ones in force ticked.
#[derive(Clone)]
pub struct Filter {
    pub label: SharedString,
    pub choices: Vec<Choice>,
    pub values: Vec<String>,
    pub pick: Pick,
}

/// A button of the toolbar that lists `choices`, with the one in force written on it.
pub fn choice_button(
    theme: &Theme,
    id: &'static str,
    glyph: AssetIcon,
    name: impl Into<SharedString>,
    choices: Vec<Choice>,
    value: String,
    pick: Pick,
) -> AnyElement {
    let label = choices.iter().find(|choice| choice.value == value);
    let label = label.map(|choice| choice.label.clone()).unwrap_or_default();
    let values = [value];
    menu_button(theme, id, glyph, label, name)
        .dropdown_menu(move |menu, _, _| {
            let menu = menu.scrollable(true).max_h(px(MENU_HEIGHT));
            choice_items(menu, &choices, &values, &pick)
        })
        .into_any_element()
}

/// A submenu under the filters: its name, and what fills it.
pub type Submenu = (SharedString, Rc<dyn Fn(PopupMenu) -> PopupMenu>);

/// Every filter of a list in one menu, and how many are in force.
pub fn filter_button(
    theme: &Theme,
    filters: Vec<Filter>,
    active: usize,
    last: Option<Submenu>,
) -> AnyElement {
    let name = match active {
        0 => copy::FILTER.to_owned(),
        _ => copy::FILTERS_ON.replace("{count}", &active.to_string()),
    };
    let colors = theme.colors;
    menu_button(
        theme,
        "list-filter",
        AssetIcon::ListFilter,
        copy::FILTER,
        name,
    )
    .when(active > 0, |button| {
        button.child(
            div()
                .px(px(6.))
                .rounded_full()
                .bg(colors.primary)
                .text_color(colors.primary_foreground)
                .text_xs()
                .child(active.to_string()),
        )
    })
    .dropdown_menu(move |mut menu, window, cx| {
        for filter in &filters {
            let filter = filter.clone();
            let current = filter
                .choices
                .iter()
                .find(|choice| filter.values.contains(&choice.value))
                .or(filter.choices.first())
                .map(|choice| Icon::new(choice.icon));
            menu = menu.submenu_with_icon(
                current,
                filter_label(&filter),
                window,
                cx,
                move |menu, _, _| {
                    let menu = menu.scrollable(true).max_h(px(MENU_HEIGHT));
                    choice_items(menu, &filter.choices, &filter.values, &filter.pick)
                },
            );
        }
        if let Some((label, fill)) = last.clone() {
            let icon = Some(Icon::new(AssetIcon::Bookmark));
            menu =
                menu.separator()
                    .submenu_with_icon(icon, label, window, cx, move |menu, _, _| fill(menu));
        }
        menu
    })
    .into_any_element()
}

/// `Label`, `Label: bug` or `Label: bug +1`.
pub fn filter_label(filter: &Filter) -> String {
    let named = |value: &String| {
        let choice = filter.choices.iter().find(|choice| choice.value == *value);
        choice.map_or_else(|| value.clone(), |choice| choice.label.clone())
    };
    let chosen: Vec<_> = filter
        .values
        .iter()
        .filter(|value| !value.is_empty())
        .map(named)
        .collect();
    match chosen.as_slice() {
        [] => filter.label.to_string(),
        [one] => format!("{}: {one}", filter.label),
        [first, more @ ..] => format!("{}: {first} +{}", filter.label, more.len()),
    }
}

fn menu_button(
    theme: &Theme,
    id: &'static str,
    glyph: AssetIcon,
    label: impl Into<SharedString>,
    name: impl Into<SharedString>,
) -> KitButton {
    KitButton::new(id)
        .secondary()
        .outline()
        .border_color(theme.colors.input)
        .icon(glyph)
        .label(label)
        .accessibility_label(name)
}

/// The search field and the buttons beside it; a page too narrow gives the field its own line.
pub fn toolbar(search: impl IntoElement, buttons: Vec<AnyElement>) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(div().flex_1().min_w(px(200.)).child(search))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .children(buttons),
        )
}

/// The two lists side by side, in the page header. The chosen project goes along.
pub fn header(theme: &Theme, active: &'static str, project: Option<&str>) -> impl IntoElement {
    let project = project.map(str::to_owned);
    let tabs = Tabs::new(
        "tracker-tabs",
        vec![
            TabItem::new(PULL_REQUESTS, copy::PULL_REQUESTS).icon(AssetIcon::GitPullRequestArrow),
            TabItem::new(ISSUES, copy::ISSUES).icon(AssetIcon::CircleDot),
        ],
        active,
    )
    .aria_label(copy::TRACKER_TABS)
    .on_change(move |chosen, _, cx| {
        if chosen == active {
            return;
        }
        let path = format!("/{chosen}");
        let path = match &project {
            Some(project) => with_query(&path, &[("projectId", project)]),
            None => path,
        };
        crate::shell::navigate(path, cx);
    });
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(38.))
        .px_6()
        .border_b_1()
        .border_color(theme.colors.border)
        .child(tabs)
}

pub const PULL_REQUESTS: &str = "pull-requests";
pub const ISSUES: &str = "issues";

pub fn with_query(path: &str, pairs: &[(&str, &str)]) -> String {
    let Some(mut url) = ortres_shared::url::parse_url(&format!("http://localhost{path}"), None)
    else {
        return path.to_owned();
    };
    url.query_pairs_mut().extend_pairs(pairs);
    format!("{}?{}", url.path(), url.query().unwrap_or_default())
}

/// The width the toolbar and every row keep to.
pub fn column(content: impl IntoElement) -> Div {
    div()
        .w_full()
        .flex()
        .justify_center()
        .child(div().w_full().max_w(px(PAGE_WIDTH)).px_6().child(content))
}

pub struct Chip {
    pub key: String,
    pub label: String,
    pub remove: Rc<dyn Fn(&mut Window, &mut App)>,
}

/// One tab of a list or of a page: its id, its name, and what stands behind the name.
pub struct ViewTab {
    pub id: &'static str,
    pub label: &'static str,
    pub after: Option<AnyElement>,
}

/// How many a tab holds; nothing for none.
pub fn tab_count(theme: &Theme, count: Option<Count>) -> Option<AnyElement> {
    let (count, more) = count.filter(|(count, _)| *count > 0)?;
    let colors = theme.colors;
    Some(
        div()
            .px(px(6.))
            .rounded_full()
            .border_1()
            .border_color(colors.border)
            .bg(colors.surface_raised)
            .text_xs()
            .child(format!("{count}{}", if more { "+" } else { "" }))
            .into_any_element(),
    )
}

/// Tabs in one line, the chosen one underlined.
pub fn view_tabs(
    theme: &Theme,
    id: &'static str,
    name: &'static str,
    tabs: Vec<ViewTab>,
    current: Option<&'static str>,
    pick: Pick,
) -> Stateful<Div> {
    let colors = theme.colors;
    div()
        .id(id)
        .role(Role::TabList)
        .aria_label(name)
        .flex()
        .flex_wrap()
        .children(tabs.into_iter().map(|tab| {
            let pick = pick.clone();
            let chosen = current == Some(tab.id);
            div()
                .id(SharedString::from(format!("{id}-{}", tab.id)))
                .role(Role::Tab)
                .aria_label(tab.label)
                .aria_selected(chosen)
                .tab_index(0)
                .flex()
                .items_center()
                .gap(px(6.))
                .h(px(38.))
                .px_3()
                .border_b_2()
                .border_color(colors.transparent)
                .text_sm()
                .whitespace_nowrap()
                .text_color(colors.muted_foreground)
                .cursor_pointer()
                .hover(|tab| tab.text_color(colors.foreground))
                .focus_visible(|tab| tab.bg(colors.accent))
                .when(chosen, |tab| {
                    tab.border_color(colors.info_foreground)
                        .text_color(colors.foreground)
                        .font_weight(FontWeight::SEMIBOLD)
                })
                .on_click(move |_, window, cx| pick(tab.id, window, cx))
                .child(tab.label)
                .children(tab.after)
        }))
}

/// Every filter in force, each with its own way off.
pub fn filter_chips(
    theme: &Theme,
    chips: Vec<Chip>,
    clear: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Option<AnyElement> {
    if chips.is_empty() {
        return None;
    }
    let colors = theme.colors;
    let chosen = theme.chosen_row();
    let chips = chips.into_iter().map(|chip| {
        let hint = copy::REMOVE_FILTER.replace("{filter}", &chip.label);
        let remove = chip.remove;
        div()
            .id(SharedString::from(format!("filter-chip-{}", chip.key)))
            .role(Role::Button)
            .aria_label(hint)
            .tab_index(0)
            .flex()
            .items_center()
            .gap(px(6.))
            .px_2()
            .py(px(2.))
            .rounded(theme.sizes.radius_md)
            .border_1()
            .border_color(colors.info_foreground)
            .bg(chosen)
            .text_sm()
            .cursor_pointer()
            .hover(|chip| chip.opacity(0.8))
            .focus_visible(|chip| chip.opacity(0.8))
            .on_click(move |_, window, cx| remove(window, cx))
            .child(chip.label)
            .child(icon(AssetIcon::X, 12., colors.muted_foreground))
    });
    Some(
        div()
            .id("active-filters")
            .aria_label(copy::ACTIVE_FILTERS)
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .children(chips)
            .child(
                Button::new("clear-filters")
                    .label(copy::CLEAR_ALL)
                    .size(ButtonSize::Sm)
                    .variant(ButtonVariant::GhostMuted)
                    .on_click(clear),
            )
            .into_any_element(),
    )
}

/// The shapes of the rows to come.
pub fn ghost(theme: &Theme, rows: usize, caption: Option<String>) -> AnyElement {
    const TITLES: [f32; 7] = [480., 320., 400., 530., 320., 480., 400.];
    let muted = theme.colors.muted_foreground;
    let bar =
        |name: String, width: f32, height: f32| Skeleton::new(name).size(px(width), px(height));
    div()
        .id("list-loading")
        .aria_label(
            caption
                .clone()
                .unwrap_or_else(|| copy::LOADING_PULL_REQUESTS.to_owned()),
        )
        .flex()
        .flex_col()
        .gap(px(2.))
        .children(caption.map(|caption| {
            div()
                .px_3()
                .pb_1()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(muted)
                .child(caption)
        }))
        .children((0..rows).map(|index| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py(px(10.))
                .child(bar(format!("list-loading-{index}-state"), 16., 16.))
                .child(div().flex_1().min_w_0().overflow_hidden().child(bar(
                    format!("list-loading-{index}-title"),
                    TITLES[index % TITLES.len()],
                    16.,
                )))
                .child(bar(format!("list-loading-{index}-age"), 56., 12.))
        }))
        .into_any_element()
}

/// What a row says: the title, a quiet line under it, and what it came to at the right.
pub struct RowLines {
    pub title: String,
    /// The number, who and when.
    pub facts: Vec<String>,
    pub meta: Vec<AnyElement>,
    pub side: Vec<AnyElement>,
    /// The row is the one open beside the list.
    pub open: bool,
}

/// The place of a row in the frame around its neighbours.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Edges {
    pub first: bool,
    pub last: bool,
}

/// One row of a list, opened with a click or the keyboard.
pub fn list_row(
    theme: &Theme,
    id: String,
    name: String,
    glyph: AnyElement,
    lines: RowLines,
    edges: Edges,
    open: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let colors = theme.colors;
    let radius = theme.sizes.radius_lg;
    div()
        .id(SharedString::from(id))
        .role(Role::Button)
        .aria_label(name)
        .tab_index(0)
        .relative()
        .w_full()
        .flex()
        .items_start()
        .gap_3()
        .px(px(14.))
        .py(px(10.))
        .bg(colors.card)
        .border_color(colors.border)
        .border_x_1()
        .border_b_1()
        .when(edges.first, |row| {
            row.border_t_1().rounded_tl(radius).rounded_tr(radius)
        })
        .when(edges.last, |row| row.rounded_bl(radius).rounded_br(radius))
        .cursor_pointer()
        .hover(|row| row.bg(colors.accent))
        .focus_visible(|row| row.bg(colors.accent))
        .when(lines.open, |row| {
            let chosen = theme.chosen_row();
            row.bg(chosen).hover(|row| row.bg(chosen)).child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(3.))
                    .bg(colors.info_foreground),
            )
        })
        .on_click(open)
        .child(div().flex_none().w(px(16.)).pt(px(2.)).child(glyph))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    div()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(lines.title),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_x_2()
                        .gap_y_1()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .child(div().min_w_0().truncate().child(lines.facts.join(" · ")))
                        .children(lines.meta),
                ),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .flex_col()
                .items_end()
                .gap(px(2.))
                .text_xs()
                .text_color(colors.muted_foreground)
                .children(lines.side),
        )
        .into_any_element()
}

/// Who it is assigned to, as pictures; nothing when nobody is.
pub fn row_assignees(theme: &Theme, id: &str, assignees: &[Actor]) -> Option<AnyElement> {
    if assignees.is_empty() {
        return None;
    }
    let names: Vec<_> = assignees.iter().map(|it| it.login.as_str()).collect();
    let more = assignees.len().saturating_sub(3);
    Some(
        hinted(
            format!("row-assignees-{id}"),
            copy::ASSIGNED_TO_NAMES.replace("{names}", &names.join(", ")),
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(2.))
                .children(
                    assignees
                        .iter()
                        .take(3)
                        .map(|it| avatar(theme, Some(it), 16.)),
                )
                .when(more > 0, |row| row.child(format!("+{more}"))),
        )
        .into_any_element(),
    )
}

/// `difficulty: easy` is the choice `easy` of the group `difficulty`.
pub fn grouped_label(label: &str) -> Option<(&str, &str)> {
    let (group, name) = label.split_once(": ")?;
    (!group.trim().is_empty() && !name.trim().is_empty()).then_some((group, name))
}

/// `difficulty` as the name of a button.
pub fn capitalized(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters
        .next()
        .map(|letter| letter.to_uppercase().to_string());
    first.unwrap_or_default() + letters.as_str()
}

/// The labels that nine rows in ten have. They tell no row from another, so rows leave them out.
pub fn common_labels<'a>(rows: impl Iterator<Item = &'a [Label]>) -> HashSet<String> {
    let mut total = 0;
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for labels in rows {
        total += 1;
        for label in labels {
            *seen.entry(&label.name).or_default() += 1;
        }
    }
    seen.into_iter()
        .filter(|(_, count)| total >= 5 && count * 10 >= total * 9)
        .map(|(name, _)| name.to_owned())
        .collect()
}

/// The first labels that are not `common`, and how many more there are.
pub fn row_labels(
    theme: &Theme,
    id: &str,
    labels: &[Label],
    common: &HashSet<String>,
    room: usize,
) -> Option<AnyElement> {
    let labels: Vec<_> = labels
        .iter()
        .filter(|label| !common.contains(&label.name))
        .collect();
    if labels.is_empty() {
        return None;
    }
    let more = labels.len().saturating_sub(room);
    let chips = labels.into_iter().take(room).map(|label| {
        let dot = label_color(label.color.as_deref()).unwrap_or(theme.colors.muted_foreground);
        let name = grouped_label(&label.name).map_or(label.name.as_str(), |(_, name)| name);
        hinted(
            format!("row-label-{id}-{}", label.name),
            label.name.clone(),
            div()
                .flex()
                .flex_none()
                .max_w(px(160.))
                .items_center()
                .gap(px(5.))
                .px(px(7.))
                .rounded_full()
                .border_1()
                .border_color(theme.colors.input)
                .text_color(theme.colors.foreground)
                .child(div().flex_none().size(px(8.)).rounded_full().bg(dot))
                .child(div().min_w_0().truncate().child(name.to_owned())),
        )
    });
    Some(
        div()
            .flex()
            .items_center()
            .gap_2()
            .children(chips)
            .when(more > 0, |row| row.child(format!("+{more}")))
            .into_any_element(),
    )
}

/// The narrowest window that shows one row's page beside the list.
const BESIDE: f32 = 760.;

/// Whether the rows have room for no more than their title.
pub fn is_tight(window: &Window, beside: bool) -> bool {
    beside || f32::from(window.viewport_size().width) < 900.
}

/// What is open beside the list, over it in a narrow window.
pub fn beside(theme: &Theme, window: &Window, page: impl IntoElement) -> AnyElement {
    let width = f32::from(window.viewport_size().width);
    let panel = div()
        .flex_none()
        .min_h_0()
        .border_l_1()
        .border_color(theme.colors.input)
        .bg(theme.colors.background)
        .child(page);
    if width <= BESIDE {
        panel
            .occlude()
            .absolute()
            .top(px(38.))
            .bottom_0()
            .right_0()
            .w(px((width * 0.88).min(384.)))
            .into_any_element()
    } else {
        panel
            .w(px((width * 0.52).clamp(400., 900.)))
            .into_any_element()
    }
}

/// What closes the page beside a list.
pub type Close = Rc<dyn Fn(&mut Window, &mut App)>;

pub fn close_button(close: &Close) -> AnyElement {
    let close = close.clone();
    IconButton::new("beside-close", Icon::new(AssetIcon::X))
        .label(copy::CLOSE_DETAILS)
        .variant(ButtonVariant::Ghost)
        .size(ButtonSize::IconSm)
        .on_click(move |_, window, cx| close(window, cx))
        .into_any_element()
}

/// `Updating pull requests` and the like, centred under the rows.
pub fn note(theme: &Theme, busy: bool, text: &'static str) -> AnyElement {
    div()
        .flex()
        .items_center()
        .justify_center()
        .gap_2()
        .py_3()
        .text_xs()
        .text_color(theme.colors.muted_foreground)
        .when(busy, |row| {
            row.child(Spinner::new("list-busy").size(SpinnerSize::Xs))
        })
        .child(text)
        .into_any_element()
}

/// The projects of the workspace, as the toolbar offers them.
#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub id: String,
    pub title: String,
}

/// `None` until the server said which projects there are.
pub fn projects(cx: &App) -> Option<Vec<Project>> {
    let shell = Live::get(cx)?.shell()?;
    let snapshot = shell.snapshot.as_ref()?;
    let text = |project: &Value, key: &str| Some(project.get(key)?.as_str()?.to_owned());
    Some(
        snapshot
            .projects
            .iter()
            .filter_map(|row| {
                Some(Project {
                    id: text(row.value(), "id")?,
                    title: text(row.value(), "title")?,
                })
            })
            .collect(),
    )
}

/// The project the list is limited to, or all of them.
pub fn project_button(
    theme: &Theme,
    projects: &[Project],
    current: Option<&str>,
    pick: Pick,
) -> AnyElement {
    let label = projects
        .iter()
        .find(|project| Some(project.id.as_str()) == current)
        .map_or(copy::ALL_PROJECTS, |project| project.title.as_str())
        .to_owned();
    let mut choices = vec![Choice::new("", copy::ALL_PROJECTS, AssetIcon::Layers)];
    choices.extend(
        projects
            .iter()
            .map(|project| Choice::new(&project.id, &project.title, AssetIcon::Folder)),
    );
    let name = copy::PROJECT_NAME.replace("{name}", &label);
    let value = current.unwrap_or_default().to_owned();
    choice_button(
        theme,
        "list-project",
        AssetIcon::Folder,
        name,
        choices,
        value,
        pick,
    )
}

pub fn page(theme: &Theme) -> Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .bg(theme.colors.background)
        .text_color(theme.colors.foreground)
}

/// The first choice of a filter, then the names; one in force that no row shows is kept.
pub fn named_choices(
    all: &'static str,
    names: Vec<String>,
    values: &[String],
    glyph: AssetIcon,
) -> Vec<Choice> {
    let missing: Vec<_> = values
        .iter()
        .filter(|it| !names.contains(it))
        .cloned()
        .collect();
    let named = missing.into_iter().chain(names);
    std::iter::once(Choice::new("", all, AssetIcon::Layers))
        .chain(named.map(|name| Choice::new(name.clone(), name, glyph)))
        .collect()
}

/// Turns `value` on or off; the empty choice turns every one off.
pub fn toggle(values: &mut Vec<String>, value: &str) {
    if value.is_empty() {
        values.clear();
    } else if let Some(index) = values.iter().position(|it| it == value) {
        values.remove(index);
    } else {
        values.push(value.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn label(name: &str) -> Label {
        Label {
            name: name.to_owned(),
            ..Label::default()
        }
    }

    #[test]
    fn a_label_on_nearly_every_row_is_left_out() {
        let mut rows = vec![vec![label("needs-triage"), label("bug")]; 2];
        rows.extend(vec![vec![label("needs-triage")]; 3]);
        let common = common_labels(rows.iter().map(Vec::as_slice));
        assert_eq!(common, HashSet::from(["needs-triage".to_owned()]));
        let few = common_labels(rows[..3].iter().map(Vec::as_slice));
        assert!(few.is_empty());
    }

    #[test]
    fn a_filter_says_what_is_in_force() {
        let filter = |values: &[&str]| {
            filter_label(&Filter {
                label: "Label".into(),
                choices: vec![Choice::new("difficulty: easy", "easy", AssetIcon::Tag)],
                values: values.iter().map(|it| (*it).to_owned()).collect(),
                pick: Rc::new(|_, _, _| {}),
            })
        };
        assert_eq!(filter(&[""]), "Label");
        assert_eq!(filter(&["difficulty: easy"]), "Label: easy");
        assert_eq!(filter(&["bug", "difficulty: easy"]), "Label: bug +1");
        assert_eq!(
            grouped_label("difficulty: easy"),
            Some(("difficulty", "easy"))
        );
        assert_eq!(grouped_label("bug"), None);
    }
}
