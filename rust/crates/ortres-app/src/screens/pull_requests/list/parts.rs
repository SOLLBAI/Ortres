//! What the lists of pull requests and of issues share: the page around them, their menus, the
//! chips of the filters in force, and the two lines of a row.

use std::rc::Rc;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants};
use gpui_kit::component::menu::{DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use serde_json::Value;

use super::strings as copy;
use crate::live::Live;
use crate::screens::pull_requests::detail::label_color;
use crate::screens::pull_requests::detail::model::{Actor, Label};
use crate::screens::pull_requests::detail::parts::{avatar, hinted, icon};
use crate::theme::Theme;
use crate::ui::{
    Badge, BadgeSize, BadgeVariant, Button, ButtonSize, ButtonVariant, Skeleton, Spinner,
    SpinnerSize, TabItem, Tabs,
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
    pub label: &'static str,
    pub choices: Vec<Choice>,
    pub values: Vec<String>,
    pub pick: Pick,
}

/// A button of the toolbar that lists `choices`.
pub fn choice_button(
    id: &'static str,
    glyph: AssetIcon,
    label: impl Into<SharedString>,
    name: impl Into<SharedString>,
    choices: Vec<Choice>,
    value: String,
    pick: Pick,
) -> AnyElement {
    let values = [value];
    menu_button(id, glyph, label, name)
        .dropdown_menu(move |menu, _, _| {
            let menu = menu.scrollable(true).max_h(px(MENU_HEIGHT));
            choice_items(menu, &choices, &values, &pick)
        })
        .into_any_element()
}

/// The filter menu; `None` is a line between two groups of filters.
pub fn filter_button(name: impl Into<SharedString>, filters: Vec<Option<Filter>>) -> AnyElement {
    menu_button("list-filter", AssetIcon::ListFilter, copy::FILTER, name)
        .dropdown_menu(move |mut menu, window, cx| {
            for filter in &filters {
                let Some(filter) = filter.clone() else {
                    menu = menu.separator();
                    continue;
                };
                let current = filter
                    .choices
                    .iter()
                    .find(|choice| filter.values.contains(&choice.value))
                    .or(filter.choices.first())
                    .map(|choice| Icon::new(choice.icon));
                menu =
                    menu.submenu_with_icon(current, filter.label, window, cx, move |menu, _, _| {
                        let menu = menu.scrollable(true).max_h(px(MENU_HEIGHT));
                        choice_items(menu, &filter.choices, &filter.values, &filter.pick)
                    });
            }
            menu
        })
        .into_any_element()
}

fn menu_button(
    id: &'static str,
    glyph: AssetIcon,
    label: impl Into<SharedString>,
    name: impl Into<SharedString>,
) -> KitButton {
    KitButton::new(id)
        .secondary()
        .outline()
        .icon(glyph)
        .label(label)
        .accessibility_label(name)
}

/// The search field and the buttons beside it; a narrow page gives the field its own line.
pub fn toolbar(search: impl IntoElement, buttons: Vec<AnyElement>) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(div().flex_1().min_w(px(280.)).child(search))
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
pub fn header(active: &'static str, project: Option<&str>) -> impl IntoElement {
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

/// One-click filters, of which the one in force stands out.
pub fn quick_filters(
    filters: Vec<(&'static str, String)>,
    current: Option<&'static str>,
    pick: Pick,
) -> AnyElement {
    div()
        .id("quick-filters")
        .aria_label(copy::QUICK_FILTERS)
        .flex()
        .flex_wrap()
        .gap_1()
        .children(filters.into_iter().map(|(id, label)| {
            let pick = pick.clone();
            Button::new(format!("quick-{id}"))
                .label(label)
                .size(ButtonSize::Xs)
                .variant(if current == Some(id) {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::GhostMuted
                })
                .on_click(move |_, window, cx| pick(id, window, cx))
        }))
        .into_any_element()
}

/// Every filter in force, each with its own way off.
pub fn filter_chips(
    chips: Vec<Chip>,
    clear: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Option<AnyElement> {
    if chips.is_empty() {
        return None;
    }
    let several = chips.len() > 1;
    let chips = chips.into_iter().map(|chip| {
        let hint = copy::REMOVE_FILTER.replace("{filter}", &chip.label);
        let remove = chip.remove;
        hinted(
            format!("filter-chip-{}", chip.key),
            hint,
            Badge::new(format!("filter-badge-{}", chip.key), chip.label)
                .variant(BadgeVariant::Info)
                .size(BadgeSize::Control),
        )
        .role(Role::Button)
        .tab_index(0)
        .cursor_pointer()
        .hover(|chip| chip.opacity(0.8))
        .focus_visible(|chip| chip.opacity(0.8))
        .on_click(move |_, window, cx| remove(window, cx))
    });
    Some(
        div()
            .id("active-filters")
            .aria_label(copy::ACTIVE_FILTERS)
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .children(chips)
            .when(several, |row| {
                row.child(
                    Button::new("clear-filters")
                        .label(copy::CLEAR_ALL)
                        .size(ButtonSize::Xs)
                        .variant(ButtonVariant::GhostMuted)
                        .on_click(clear),
                )
            })
            .into_any_element(),
    )
}

/// The shapes of the rows to come.
pub fn ghost(theme: &Theme, rows: usize, caption: Option<String>) -> AnyElement {
    const TITLES: [f32; 7] = [480., 320., 400., 530., 320., 480., 400.];
    const METAS: [f32; 7] = [320., 260., 320., 200., 260., 320., 260.];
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
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .flex_col()
                        .gap(px(6.))
                        .child(bar(
                            format!("list-loading-{index}-title"),
                            TITLES[index % TITLES.len()],
                            16.,
                        ))
                        .child(bar(
                            format!("list-loading-{index}-meta"),
                            METAS[index % METAS.len()],
                            14.,
                        )),
                )
                .child(bar(format!("list-loading-{index}-age"), 56., 12.))
        }))
        .into_any_element()
}

/// What a row says, in the places the web page puts it.
pub struct RowLines {
    pub number: String,
    pub title: String,
    pub signals: Vec<AnyElement>,
    pub status: Option<AnyElement>,
    pub meta: Vec<AnyElement>,
    pub age: String,
}

/// One row of a list, opened with a click or the keyboard.
pub fn list_row(
    theme: &Theme,
    id: String,
    name: String,
    glyph: AnyElement,
    lines: RowLines,
    open: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let colors = theme.colors;
    let small = theme.typography.text_2xs;
    div()
        .id(SharedString::from(id))
        .role(Role::Button)
        .aria_label(name)
        .tab_index(0)
        .w_full()
        .flex()
        .items_center()
        .gap_2()
        .px_3()
        .py(px(10.))
        .rounded(theme.sizes.radius_md)
        .border_1()
        .border_color(colors.transparent)
        .cursor_pointer()
        .hover(|row| row.bg(colors.accent.opacity(0.6)))
        .focus_visible(|row| row.border_color(colors.ring))
        .on_click(open)
        .child(
            div()
                .flex_none()
                .w(px(16.))
                .mt(px(3.))
                .self_start()
                .child(glyph),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .min_w_0()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex_none()
                                .text_size(small)
                                .font_weight(FontWeight::MEDIUM)
                                .font_family(theme.typography.code_font_family.clone())
                                .text_color(colors.muted_foreground)
                                .child(lines.number),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(rems(0.8125))
                                .line_height(px(18.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(lines.title),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap_1()
                                .children(lines.signals),
                        )
                        .child(div().flex_1())
                        .children(
                            lines
                                .status
                                .map(|status| div().flex_none().text_size(small).child(status)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .min_w_0()
                        .items_center()
                        .gap(px(6.))
                        .overflow_hidden()
                        .text_size(small)
                        .line_height(px(16.))
                        .text_color(colors.muted_foreground)
                        .children(lines.meta)
                        .child(div().flex_1())
                        .child(div().flex_none().child(lines.age)),
                ),
        )
        .into_any_element()
}

pub fn row_author(theme: &Theme, id: &str, actor: Option<&Actor>) -> AnyElement {
    let login = actor.map_or("ghost", |it| it.login.as_str()).to_owned();
    let hint = actor.map_or_else(|| login.clone(), Actor::full_name);
    hinted(
        format!("row-author-{id}"),
        hint,
        div()
            .flex()
            .min_w_0()
            .max_w(px(160.))
            .items_center()
            .gap_1()
            .child(avatar(theme, actor, 14.))
            .child(div().min_w_0().truncate().child(login)),
    )
    .into_any_element()
}

/// Who it is assigned to; nothing when nobody is.
pub fn row_assignees(theme: &Theme, id: &str, assignees: &[Actor]) -> Option<AnyElement> {
    let first = assignees.first()?;
    let names: Vec<_> = assignees.iter().map(|it| it.login.as_str()).collect();
    let more = assignees.len() - 1;
    Some(
        hinted(
            format!("row-assignees-{id}"),
            copy::ASSIGNED_TO_NAMES.replace("{names}", &names.join(", ")),
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .child(icon(
                    AssetIcon::ArrowRight,
                    12.,
                    theme.colors.muted_foreground,
                ))
                .child(avatar(theme, Some(first), 14.))
                .child(div().max_w(px(128.)).truncate().child(first.login.clone()))
                .when(more > 0, |row| row.child(format!("+{more}"))),
        )
        .into_any_element(),
    )
}

/// The first labels, and how many more there are.
pub fn row_labels(theme: &Theme, labels: &[Label], room: usize) -> Option<AnyElement> {
    if labels.is_empty() {
        return None;
    }
    let more = labels.len().saturating_sub(room);
    let chips = labels.iter().take(room).map(|label| {
        let dot = label_color(label.color.as_deref()).unwrap_or(theme.colors.muted_foreground);
        div()
            .flex()
            .flex_none()
            .max_w(px(160.))
            .items_center()
            .gap_1()
            .px(px(6.))
            .rounded_full()
            .border_1()
            .border_color(theme.colors.border)
            .text_size(theme.typography.text_3xs)
            .child(div().flex_none().size(px(6.)).rounded_full().bg(dot))
            .child(div().min_w_0().truncate().child(label.name.clone()))
    });
    Some(
        div()
            .flex()
            .min_w_0()
            .items_center()
            .gap_1()
            .children(chips)
            .when(more > 0, |row| row.child(format!("+{more}")))
            .into_any_element(),
    )
}

/// The heading over a group of rows, with how many there are.
pub fn group_heading(
    theme: &Theme,
    glyph: AssetIcon,
    label: String,
    count: Option<usize>,
) -> AnyElement {
    let colors = &theme.colors;
    let quiet = colors.muted_foreground.opacity(0.7);
    div()
        .flex()
        .items_center()
        .gap_2()
        .px_3()
        .pb_2()
        .text_size(rems(0.6875))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(quiet)
        .child(icon(glyph, 14., quiet))
        .child(div().min_w_0().truncate().child(label))
        .children(count.map(|count| {
            div()
                .flex_none()
                .text_color(colors.muted_foreground.opacity(0.5))
                .child(count.to_string())
        }))
        .child(div().flex_1().min_w_2().h(px(1.)).bg(colors.border))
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
pub fn project_button(projects: &[Project], current: Option<&str>, pick: Pick) -> AnyElement {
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
        "list-project",
        AssetIcon::Folder,
        label,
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
