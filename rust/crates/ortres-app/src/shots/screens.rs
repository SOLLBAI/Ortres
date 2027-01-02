//! Pictures of the screens that draw themselves, each on the data recorded in its folder.

use std::sync::Arc;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_app::screens;
use ortres_app::theme::Theme;

/// The workflows page on a recorded run; `selected` picks what an address would.
fn workflows_page(theme: &Theme, open: bool, cx: &mut App) -> AnyView {
    let theme = theme.clone();
    cx.new(|cx| {
        let recorded = screens::workflows::run::recorded();
        let mut page = screens::workflows::list::WorkflowsPage::new(theme, cx);
        let selected = open.then_some(recorded.selected.as_str());
        page.record(
            recorded.snapshot,
            selected,
            recorded.detail,
            recorded.threads,
            recorded.now,
            cx,
        );
        page
    })
    .into()
}

/// A part of a page at its own width, on the page's background.
struct Part {
    theme: Theme,
    background: Hsla,
    /// The page's own width when `None`.
    width: Option<f32>,
    view: AnyView,
}

impl Render for Part {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(self.background)
            .text_color(self.theme.colors.foreground)
            .child(
                div()
                    .h_full()
                    .map(|part| match self.width {
                        Some(width) => part.w(px(width)),
                        None => part.w_full(),
                    })
                    .child(self.view.clone()),
            )
    }
}

fn part(theme: &Theme, width: Option<f32>, view: AnyView, cx: &mut App) -> AnyView {
    on_background(theme, theme.colors.background, width, view, cx)
}

fn on_background(
    theme: &Theme,
    background: Hsla,
    width: Option<f32>,
    view: AnyView,
    cx: &mut App,
) -> AnyView {
    let theme = theme.clone();
    cx.new(|_| Part {
        theme,
        background,
        width,
        view,
    })
    .into()
}

pub fn workflows(theme: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    workflows_page(theme, false, cx)
}

pub fn workflows_run(theme: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    workflows_page(theme, true, cx)
}

pub fn workflows_definitions(theme: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    let theme = theme.clone();
    cx.new(|_| screens::workflows::list::Definitions::recorded(theme))
        .into()
}

pub fn sidebar(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    let own = theme.clone();
    let view = cx.new(|cx| ortres_app::shell::sidebar::SidebarView::recorded(own, window, cx));
    on_background(theme, theme.colors.sidebar, Some(288.), view.into(), cx)
}

pub fn thread_git(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    let view = cx.new(|cx| screens::thread::git::GitBar::recorded(window, cx));
    part(theme, None, view.into(), cx)
}

pub fn thread_details(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    let view = cx.new(|cx| screens::thread::panel::details::DetailsView::recorded(window, cx));
    on_background(theme, theme.colors.card, Some(320.), view.into(), cx)
}

pub fn thread_related(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    let view = screens::thread::panel::related::recorded(window, cx);
    on_background(theme, theme.colors.card, Some(320.), view, cx)
}

pub fn worktrees(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    let view = cx.new(|cx| screens::worktrees::Recorded::new(window, cx));
    on_background(theme, theme.colors.popover, Some(576.), view.into(), cx)
}

pub fn script_editor(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    let view = screens::thread::scripts::recorded_editor(window, cx);
    on_background(theme, theme.colors.popover, Some(512.), view, cx)
}

fn palette(theme: &Theme, typed: &str, window: &mut Window, cx: &mut App) -> AnyView {
    let own = theme.clone();
    let view = cx.new(|cx| ortres_app::shell::palette::Palette::recorded(own, typed, window, cx));
    on_background(theme, theme.colors.popover, Some(576.), view.into(), cx)
}

pub fn command_palette(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    palette(theme, "", window, cx)
}

pub fn command_palette_search(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    palette(theme, "re", window, cx)
}

struct Toasts(Vec<AnyView>);

impl Render for Toasts {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .items_end()
            .gap_3()
            .p_4()
            .children(self.0.clone())
    }
}

pub fn notifications(theme: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    use ortres_app::shell::notifications::{Alert, rules::Kind, strings, toast};

    // A toast starts out invisible; a picture is taken before its entry ends.
    cx.set_reduce_motion(true);
    let shown = [
        (Kind::Completion, false, strings::THREAD_COMPLETED),
        (Kind::Input, false, strings::APPROVAL_NEEDED),
        (Kind::Input, true, strings::THREAD_FAILED),
    ];
    let toasts = shown
        .into_iter()
        .map(|(kind, failed, title)| {
            let (body, tag) = ("Draw the chat composer".to_owned(), title.to_owned());
            cx.new(|_| {
                toast(Alert {
                    kind,
                    failed,
                    title,
                    body,
                    tag,
                    path: "/".to_owned(),
                    action: strings::OPEN_THREAD,
                })
            })
            .into()
        })
        .collect();
    let view = cx.new(|_| Toasts(toasts));
    part(theme, Some(416.), view.into(), cx)
}

pub fn updates(theme: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    let view = cx.new(ortres_app::shell::updates::Updates::recorded);
    on_background(theme, theme.colors.sidebar, Some(288.), view.into(), cx)
}

fn snooze_form(
    theme: &Theme,
    mode: screens::snooze::Mode,
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    let view = cx.new(|cx| screens::snooze::SnoozeForm::recorded(mode, window, cx));
    on_background(theme, theme.colors.popover, Some(448.), view.into(), cx)
}

pub fn snooze_date(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    snooze_form(theme, screens::snooze::Mode::Date, window, cx)
}

pub fn snooze_duration(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    snooze_form(theme, screens::snooze::Mode::Duration, window, cx)
}

macro_rules! recorded {
    ($name:ident, $($path:ident)::+, $screen:ident, $model:ident $(, $more:expr)+) => {
        pub fn $name(theme: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
            let theme = theme.clone();
            cx.new(|_| {
                screens::$($path)::+::$screen::new(
                    theme,
                    screens::$($path)::+::$model::recorded(),
                    $($more),+
                )
            })
            .into()
        }
    };
}

fn marketplace_picture(
    picture: screens::marketplace::Picture,
    theme: &Theme,
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    ortres_app::theme::apply_to_gpui_kit(theme, cx);
    screens::marketplace::recorded(picture, window, cx).into()
}

pub fn marketplace(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    marketplace_picture(screens::marketplace::Picture::Catalog, theme, window, cx)
}

pub fn marketplace_detail(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    marketplace_picture(screens::marketplace::Picture::Detail, theme, window, cx)
}

pub fn marketplace_install(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    marketplace_picture(screens::marketplace::Picture::Install, theme, window, cx)
}

recorded!(
    settings_about,
    settings::about,
    AboutScreen,
    AboutModel,
    Arc::new(|_| {})
);
recorded!(
    settings_agent_profiles,
    settings::agent_profiles,
    AgentProfilesScreen,
    AgentProfilesModel,
    Arc::new(|_| {})
);
recorded!(
    settings_browser,
    settings::browser,
    BrowserScreen,
    BrowserModel,
    Arc::new(|_| {})
);
recorded!(
    settings_devices,
    settings::devices,
    DevicesScreen,
    DevicesModel,
    Arc::new(|_| {})
);
recorded!(
    settings_diagnostics,
    settings::diagnostics,
    DiagnosticsScreen,
    DiagnosticsModel,
    Arc::new(|_| {})
);
recorded!(
    settings_general,
    settings::general,
    GeneralScreen,
    GeneralModel,
    Arc::new(|_| {})
);
recorded!(
    settings_keybindings,
    settings::keybindings,
    KeybindingsScreen,
    KeybindingsModel,
    Arc::new(|_| {})
);
recorded!(
    settings_secrets,
    settings::secrets,
    SecretsScreen,
    SecretsModel,
    Arc::new(|_| {})
);
recorded!(
    settings_snap_shot,
    settings::snap_shot,
    SnapShotScreen,
    SnapShotModel,
    Arc::new(|_| {})
);
recorded!(
    settings_storage,
    settings::storage,
    StorageScreen,
    StorageModel,
    Arc::new(|_| {})
);
recorded!(
    settings_voice,
    settings::voice,
    VoiceScreen,
    VoiceModel,
    Arc::new(|_| {})
);
recorded!(
    settings_inference,
    settings::inference,
    InferenceScreen,
    InferenceModel,
    Arc::new(|_| {}),
    Arc::new(|_, _| {})
);
fn usage_picture(metric: screens::usage::UsageMetric, theme: &Theme, cx: &mut App) -> AnyView {
    ortres_app::theme::apply_to_gpui_kit(theme, cx);
    let theme = theme.clone();
    let run: screens::usage::OnUsageCommand = Arc::new(|_| screens::usage::ActionOutcome::Success);
    let mut model = screens::usage::UsageModel::recorded();
    model.select_metric(metric, &run);
    cx.new(|_| screens::usage::UsageScreen::new(theme, model, run))
        .into()
}

pub fn usage(theme: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    usage_picture(screens::usage::UsageMetric::Cost, theme, cx)
}

pub fn usage_limits_tab(theme: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    usage_picture(screens::usage::UsageMetric::Limits, theme, cx)
}

pub fn usage_tokens(theme: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    usage_picture(screens::usage::UsageMetric::Tokens, theme, cx)
}
fn welcome_picture(
    picture: screens::welcome::Picture,
    theme: &Theme,
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    ortres_app::theme::apply_to_gpui_kit(theme, cx);
    screens::welcome::recorded(picture, window, cx)
}

pub fn welcome_first(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    welcome_picture(screens::welcome::Picture::First, theme, window, cx)
}

/// The whole window after that first Welcome: no project yet.
pub fn first_start(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    let theme = theme.clone();
    cx.new(|cx| {
        ortres_app::shell::Shell::new(window, cx)
            .with_theme(theme)
            .recorded_first_start(window, cx)
    })
    .into()
}

pub fn welcome(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    welcome_picture(screens::welcome::Picture::Start, theme, window, cx)
}

pub fn welcome_review(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    welcome_picture(screens::welcome::Picture::Review, theme, window, cx)
}

fn add_project_picture(
    picture: screens::add_project::Picture,
    theme: &Theme,
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    let view = screens::add_project::recorded(picture, window, cx);
    on_background(theme, theme.colors.popover, Some(576.), view, cx)
}

pub fn add_project(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    add_project_picture(screens::add_project::Picture::Folder, theme, window, cx)
}

pub fn add_project_machine(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    add_project_picture(screens::add_project::Picture::Machine, theme, window, cx)
}

pub fn add_project_browse(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    add_project_picture(screens::add_project::Picture::Browse, theme, window, cx)
}

pub fn add_project_repository(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    add_project_picture(screens::add_project::Picture::Repository, theme, window, cx)
}

pub fn add_project_sources(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    add_project_picture(screens::add_project::Picture::Sources, theme, window, cx)
}

pub fn add_project_clone(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    add_project_picture(
        screens::add_project::Picture::Destination,
        theme,
        window,
        cx,
    )
}

pub fn add_project_new(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    add_project_picture(screens::add_project::Picture::New, theme, window, cx)
}

pub fn settings_source_control_hosts(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::settings::source_control::SourceControlScreen;
    cx.new(|cx| SourceControlScreen::recorded_at(560., window, cx))
        .into()
}

pub fn settings_source_control_trackers(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::settings::source_control::SourceControlScreen;
    cx.new(|cx| SourceControlScreen::recorded_at(1300., window, cx))
        .into()
}

pub fn settings_source_control_writing(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::settings::source_control::SourceControlScreen;
    cx.new(|cx| SourceControlScreen::recorded_at(2050., window, cx))
        .into()
}

pub fn settings_labs(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| screens::settings::labs::LabsScreen::recorded(window, cx))
        .into()
}

pub fn settings_diffs(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::settings::diffs::{DiffsScreen, Panel};
    cx.new(|cx| DiffsScreen::recorded(Panel::Diffs, window, cx))
        .into()
}

pub fn settings_worktrees(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::settings::diffs::{DiffsScreen, Panel};
    cx.new(|cx| DiffsScreen::recorded(Panel::Worktrees, window, cx))
        .into()
}

pub fn settings_source_control(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| screens::settings::source_control::SourceControlScreen::recorded(window, cx))
        .into()
}

pub fn search(theme: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    use screens::search::{SearchModel, SearchScreen};
    let theme = theme.clone();
    cx.new(|cx| {
        SearchScreen::new(
            theme,
            SearchModel::recorded(),
            Arc::new(|_| {}),
            cx.focus_handle(),
        )
    })
    .into()
}

pub fn settings_providers(theme: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    let theme = theme.clone();
    cx.new(|_| screens::settings::providers::ProvidersScreen::recorded(theme))
        .into()
}

pub fn pair(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| screens::connect::PairScreen::recorded(window, cx))
        .into()
}

pub fn settings_archived(_: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    cx.new(screens::settings::archived::ArchivedScreen::recorded)
        .into()
}

pub fn settings_skills(_: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    cx.new(screens::settings::skills::SkillsScreen::recorded)
        .into()
}

pub fn settings_chat(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::settings::chat::{ChatScreen, Panel};
    cx.new(|cx| ChatScreen::recorded(Panel::Chat, window, cx))
        .into()
}

pub fn settings_threads(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::settings::chat::{ChatScreen, Panel};
    cx.new(|cx| ChatScreen::recorded(Panel::Threads, window, cx))
        .into()
}

pub fn settings_connections(_: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    cx.new(screens::settings::connections::ConnectionsScreen::recorded)
        .into()
}

pub fn settings_connections_list(_: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    use screens::settings::connections::ConnectionsScreen;
    cx.new(|cx| ConnectionsScreen::recorded(cx).with_list())
        .into()
}

pub fn settings_connections_several(_: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    use screens::settings::connections::ConnectionsScreen;
    cx.new(|cx| ConnectionsScreen::recorded(cx).with_several(cx))
        .into()
}

pub fn settings_connections_add(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::settings::connections::ConnectionsScreen;
    cx.new(|cx| ConnectionsScreen::recorded(cx).with_add(window, cx))
        .into()
}

pub fn settings_connections_link(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::settings::connections::ConnectionsScreen;
    cx.new(|cx| ConnectionsScreen::recorded(cx).with_link(window, cx))
        .into()
}

pub fn settings_themes(_: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    cx.new(screens::settings::themes::ThemesScreen::recorded)
        .into()
}

pub fn settings_appearance(_: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    use screens::settings::appearance::AppearanceScreen;
    let rows = cx.new(AppearanceScreen::recorded);
    cx.new(|cx| screens::settings::themes::ThemesScreen::recorded(cx).with_rows(rows))
        .into()
}

pub fn settings_themes_import(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::settings::themes::ThemesScreen;
    cx.new(|cx| ThemesScreen::recorded(cx).with_import(window, cx))
        .into()
}

pub fn settings_themes_editor(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    screens::settings::themes::recorded_editor(window, cx)
}

pub fn usage_limits(_: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    cx.new(screens::usage::limits::LimitsScreen::recorded)
        .into()
}

pub fn usage_limits_prices(_: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    use screens::usage::limits::LimitsScreen;
    cx.new(|cx| LimitsScreen::recorded(cx).with_prices(cx))
        .into()
}

fn pull_request(theme: &Theme, cx: &mut App, tab: screens::pull_requests::detail::Tab) -> AnyView {
    use screens::pull_requests::detail::PullRequestScreen;
    let theme = theme.clone();
    cx.new(|_| PullRequestScreen::recorded(theme, tab)).into()
}

pub fn pull_requests_list(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::pull_requests::list::PullRequestList;
    let theme = theme.clone();
    cx.new(|cx| PullRequestList::recorded(theme, window, cx))
        .into()
}

pub fn issues_list(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    let theme = theme.clone();
    cx.new(|cx| screens::issues::list::IssueList::recorded(theme, window, cx))
        .into()
}

pub fn issues_full(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    let theme = theme.clone();
    cx.new(|cx| screens::issues::list::IssueList::recorded_full(theme, window, cx))
        .into()
}

pub fn issues_beside(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::issues::list::IssueList;
    let theme = theme.clone();
    cx.new(|cx| IssueList::recorded_full(theme, window, cx).with_recorded_issue(window, cx))
        .into()
}

pub fn issue_detail(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    let theme = theme.clone();
    cx.new(|cx| screens::issues::detail::IssueScreen::recorded(theme, window, cx))
        .into()
}

pub fn issue_comments(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    let theme = theme.clone();
    cx.new(|cx| {
        let screen = screens::issues::detail::IssueScreen::recorded(theme, window, cx);
        screen.show_recorded_comments();
        screen
    })
    .into()
}

fn pull_request_end(theme: &Theme, cx: &mut App, without: bool) -> AnyView {
    use screens::pull_requests::detail::{PullRequestScreen, Tab};
    let theme = theme.clone();
    cx.new(|_| {
        let mut screen = PullRequestScreen::recorded(theme, Tab::Summary);
        screen.show_recorded_comments(without);
        screen
    })
    .into()
}

pub fn pull_request_comments(theme: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    pull_request_end(theme, cx, false)
}

pub fn pull_request_no_comments(theme: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    pull_request_end(theme, cx, true)
}

pub fn pull_request_summary(theme: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    pull_request(theme, cx, screens::pull_requests::detail::Tab::Summary)
}

pub fn pull_request_code(theme: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    use screens::pull_requests::detail::{PullRequestScreen, Tab};
    let theme = theme.clone();
    cx.new(|cx| {
        let mut screen = PullRequestScreen::recorded(theme, Tab::Code);
        screen.show_recorded_code(cx);
        screen
    })
    .into()
}

pub fn pull_request_guide(theme: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    pull_request(theme, cx, screens::pull_requests::detail::Tab::Guide)
}

pub fn pull_request_timeline(theme: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    pull_request(theme, cx, screens::pull_requests::detail::Tab::Timeline)
}

pub fn pull_request_checks(theme: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    pull_request(theme, cx, screens::pull_requests::detail::Tab::Checks)
}

pub fn pull_requests_beside(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::pull_requests::list::PullRequestList;
    let theme = theme.clone();
    cx.new(|cx| PullRequestList::recorded(theme, window, cx).with_recorded_page(cx))
        .into()
}

macro_rules! panel {
    ($name:ident, $shown:ident) => {
        pub fn $name(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
            use screens::thread::panel::recorded::{Shown, panel};
            panel(Shown::$shown, window, cx)
        }
    };
}

panel!(panel_empty, Empty);
panel!(panel_terminal, Terminal);
panel!(panel_diff, Diff);
panel!(panel_diff_split, SplitDiff);
panel!(panel_files, Files);
panel!(panel_text, Text);
panel!(panel_table, Table);
panel!(panel_notebook, Notebook);
panel!(panel_picture, Picture);
panel!(panel_document, Document);

macro_rules! browser {
    ($name:ident, $scene:ident) => {
        pub fn $name(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
            use screens::thread::panel::browser::recorded::{Scene, panel};
            panel(Scene::$scene, window, cx)
        }
    };
}

browser!(browser_connected, Connected);
browser!(browser_connecting, Connecting);
browser!(browser_failed, Failed);
browser!(browser_empty, Empty);

macro_rules! device {
    ($name:ident, $scene:ident) => {
        pub fn $name(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
            use screens::thread::panel::device::recorded::{Scene, panel};
            panel(Scene::$scene, window, cx)
        }
    };
}

device!(device_connected, Connected);
device!(device_connecting, Connecting);
device!(device_failed, Failed);
device!(device_list, List);
device!(device_setup, Setup);

pub fn thread_new(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::thread::composer::recorded::{Scene, scene};
    scene(Scene::NewThread, window, cx)
}

pub fn thread_message(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::thread::composer::recorded::{Scene, scene};
    scene(Scene::Message, window, cx)
}

pub fn thread_models(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::thread::composer::recorded::{Scene, scene};
    scene(Scene::Models, window, cx)
}

pub fn thread_working(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::thread::composer::recorded::{Scene, scene};
    scene(Scene::Working, window, cx)
}

pub fn thread_approval(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::thread::composer::recorded::{Scene, scene};
    scene(Scene::Approval, window, cx)
}

pub fn thread_question(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::thread::composer::recorded::{Scene, scene};
    scene(Scene::Question, window, cx)
}

pub fn thread_menu(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::thread::composer::recorded::{Scene, scene};
    scene(Scene::Menu, window, cx)
}

pub fn thread_stash(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::thread::composer::recorded::{Scene, scene};
    scene(Scene::Stash, window, cx)
}

pub fn thread_banners(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::thread::composer::recorded::{Scene, scene};
    scene(Scene::Banners, window, cx)
}

pub fn thread_projects(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::thread::composer::recorded::{Scene, scene};
    scene(Scene::Projects, window, cx)
}

pub fn thread_page(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::thread::composer::recorded::{Scene, scene};
    scene(Scene::Page, window, cx)
}

struct ThreadShot {
    theme: Theme,
    timeline: Entity<screens::thread::timeline::view::TimelineView>,
    find: Option<Entity<screens::thread::find::FindBar>>,
}

impl Render for ThreadShot {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .relative()
            .size_full()
            .bg(self.theme.colors.background)
            .child(self.timeline.clone())
            .children(self.find.clone())
    }
}

fn recorded_timeline(
    cx: &mut App,
    opened: bool,
) -> Entity<screens::thread::timeline::view::TimelineView> {
    use screens::thread::timeline::{recorded, view::TimelineView};
    cx.new(|cx| {
        let mut view = TimelineView::recorded(recorded::conversation(), recorded::NOW, cx);
        if opened {
            recorded::open_everything(&mut view, cx);
        }
        view
    })
}

pub fn thread_timeline(theme: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    let (theme, timeline) = (theme.clone(), recorded_timeline(cx, false));
    let find = None;
    cx.new(|_| ThreadShot {
        theme,
        timeline,
        find,
    })
    .into()
}

pub fn thread_tools(theme: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    let (theme, timeline) = (theme.clone(), recorded_timeline(cx, true));
    let find = None;
    cx.new(|_| ThreadShot {
        theme,
        timeline,
        find,
    })
    .into()
}

pub fn thread_find(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::thread::find::{FindBar, FindMatch};
    let (theme, timeline) = (theme.clone(), recorded_timeline(cx, false));
    timeline.update(cx, |view, cx| {
        let found = FindMatch {
            entry: "a1".to_owned(),
            query: "cache".to_owned(),
            occurrence: 0,
        };
        view.show_match(Some(found), cx);
    });
    let find = Some(cx.new(|cx| FindBar::recorded(window, cx)));
    cx.new(|_| ThreadShot {
        theme,
        timeline,
        find,
    })
    .into()
}

pub fn settings_projects(_: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    cx.new(screens::settings::projects::ProjectsScreen::recorded)
        .into()
}

pub fn settings_scheduled_tasks(_: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    cx.new(screens::settings::scheduled_tasks::ScheduledTasksScreen::recorded)
        .into()
}

pub fn settings_access(_: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    cx.new(screens::settings::access::AccessScreen::recorded)
        .into()
}

fn agents_page(
    team: Option<&str>,
    tab: &'static str,
    panel: bool,
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    use screens::agents::AgentsPage;
    use screens::agents::workspace::Conversation;
    let team = team.map(|id| Conversation::Team(id.to_owned()));
    cx.new(|cx| {
        let mut page = AgentsPage::recorded(team, window, cx);
        page.show(tab, panel, window, cx);
        page
    })
    .into()
}

pub fn agents(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_page(None, "chat", false, window, cx)
}

pub fn agents_team(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_page(Some("team-shop"), "chat", false, window, cx)
}

pub fn agents_lone(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_opened("docs", |_, _, _| {}, window, cx)
}

pub fn agents_tasks(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_page(Some("team-shop"), "tasks", false, window, cx)
}

/// The team chat over recorded data that `change` added to.
fn agents_with(
    change: impl FnOnce(&mut serde_json::Value),
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    use screens::agents::AgentsPage;
    use screens::agents::workspace::{Conversation, Workspace};
    let mut data = screens::agents::recorded();
    change(&mut data);
    // A menu fades in; a picture is taken before it ends.
    cx.set_reduce_motion(true);
    cx.new(|cx| {
        let workspace = cx.new(|_| {
            let mut workspace = Workspace::recorded(&data);
            workspace.show(Some(Conversation::Team("team-shop".into())));
            workspace
        });
        AgentsPage::new(workspace, window, cx)
    })
    .into()
}

pub fn agents_commands(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_with(|_| {}, window, cx)
}

pub fn agents_project_menu(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_with(
        |data| {
            if let Some(projects) = data["projects"].as_array_mut() {
                projects.push(serde_json::json!({
                    "id": "project-site",
                    "title": "Company website",
                    "workspaceRoot": "/work/website",
                }));
            }
        },
        window,
        cx,
    )
}

pub fn agents_working(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_with(
        |data| {
            if let Some(requests) = data["workspace"]["groupRequests"].as_array_mut() {
                for (id, text) in [
                    ("mia", "Plan the checkout work"),
                    ("ada", "Draw the payment form"),
                ] {
                    requests.push(serde_json::json!({
                        "id": format!("req-{id}"),
                        "groupId": "team-shop",
                        "agentId": id,
                        "status": "running",
                        "threadId": format!("thread-{id}"),
                        "text": text,
                        "createdAt": "2026-12-30T09:21:00.000Z",
                        "messageId": "m1",
                    }));
                }
            }
        },
        window,
        cx,
    )
}

fn agents_workspace(cx: &mut App) -> Entity<screens::agents::workspace::Workspace> {
    cx.new(|_| screens::agents::recorded_workspace())
}

fn agents_new_at(step: screens::agents::edit::Step, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::agents::edit::{CreateAgent, Request};
    let workspace = agents_workspace(cx);
    let request = Request {
        group: Some("team-shop".into()),
        ..Request::default()
    };
    cx.new(|cx| {
        let mut page = CreateAgent::new(workspace, request, window, cx);
        page.show(step);
        page
    })
    .into()
}

pub fn agents_new(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_new_at(screens::agents::edit::Step::Basics, window, cx)
}

pub fn agents_new_skills(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_new_at(screens::agents::edit::Step::Skills, window, cx)
}

pub fn agents_new_placement(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_new_at(screens::agents::edit::Step::Placement, window, cx)
}

fn agents_settings_at(
    section: screens::agents::team_settings::panel::Section,
    cx: &mut App,
) -> AnyView {
    use screens::agents::team_settings::TeamSettings;
    let workspace = agents_workspace(cx);
    cx.new(|cx| {
        let mut page = TeamSettings::new(workspace, "team-shop".into(), cx);
        page.pick(section, cx);
        page
    })
    .into()
}

pub fn agents_team_settings(_: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    agents_settings_at(
        screens::agents::team_settings::panel::Section::Decisions,
        cx,
    )
}

pub fn agents_team_pace(_: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    agents_settings_at(screens::agents::team_settings::panel::Section::Pace, cx)
}

fn agents_new_team_with(
    member: bool,
    advanced: bool,
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    use screens::agents::team_edit::CreateTeam;
    let workspace = agents_workspace(cx);
    cx.new(|cx| {
        let mut page = CreateTeam::new(workspace, None, None, window, cx);
        page.show(member, advanced, window, cx);
        page
    })
    .into()
}

pub fn agents_new_team(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_new_team_with(false, false, window, cx)
}

pub fn agents_new_team_advanced(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_new_team_with(false, true, window, cx)
}

pub fn agents_new_team_member(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_new_team_with(true, false, window, cx)
}

fn agents_opened(
    conversation: &str,
    open: impl FnOnce(
        &mut screens::agents::AgentsPage,
        &mut Window,
        &mut Context<screens::agents::AgentsPage>,
    ),
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    use screens::agents::AgentsPage;
    use screens::agents::workspace::Conversation;
    let conversation = if conversation.starts_with("team-") {
        Conversation::Team(conversation.to_owned())
    } else {
        Conversation::Agent(conversation.to_owned())
    };
    cx.new(|cx| {
        let mut page = AgentsPage::recorded(Some(conversation), window, cx);
        open(&mut page, window, cx);
        page
    })
    .into()
}

pub fn agents_overview(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_opened(
        "team-shop",
        |page, window, cx| page.show("tasks", true, window, cx),
        window,
        cx,
    )
}

pub fn agents_overview_agent(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_opened(
        "docs",
        |page, window, cx| page.show("tasks", true, window, cx),
        window,
        cx,
    )
}

pub fn agents_rules(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_opened(
        "team-shop",
        |page, window, cx| page.show_panel(window, cx, |panel, _, cx| panel.open_rules(cx)),
        window,
        cx,
    )
}

pub fn agents_rule_line(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_opened(
        "team-shop",
        |page, window, cx| {
            page.show_panel(window, cx, |panel, window, cx| {
                panel.edit_rule("rule-2", window, cx);
            });
        },
        window,
        cx,
    )
}

pub fn agents_add_member(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::agents::edit::{CreateAgent, Request};
    let workspace = agents_workspace(cx);
    let request = Request {
        group: Some("team-shop".into()),
        ..Request::default()
    };
    cx.new(|cx| CreateAgent::new(workspace, request, window, cx))
        .into()
}

pub fn agents_rename_team(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_opened(
        "team-shop",
        |page, window, cx| {
            page.show_panel(window, cx, |panel, window, cx| panel.rename(window, cx))
        },
        window,
        cx,
    )
}

pub fn agents_workflow(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_opened(
        "team-shop",
        |page, window, cx| page.show("workflow", false, window, cx),
        window,
        cx,
    )
}

fn agents_designer_at(mermaid: bool, window: &mut Window, cx: &mut App) -> AnyView {
    agents_opened(
        "team-shop",
        |page, window, cx| page.show_designer(mermaid, window, cx),
        window,
        cx,
    )
}

pub fn agents_designer(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_designer_at(false, window, cx)
}

pub fn agents_mermaid(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_designer_at(true, window, cx)
}

fn agents_member_at(
    tab: screens::agents::member::Tab,
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    agents_opened(
        "team-shop",
        |page, window, cx| page.show_member("leo", tab, window, cx),
        window,
        cx,
    )
}

pub fn agents_member(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_member_at(screens::agents::member::Tab::Settings, window, cx)
}

pub fn agents_member_instructions(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_member_at(screens::agents::member::Tab::Instructions, window, cx)
}

pub fn agents_member_tasks(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_member_at(screens::agents::member::Tab::Tasks, window, cx)
}

pub fn agents_session(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_opened(
        "team-shop",
        |page, _, cx| page.show_session("leo", None, cx),
        window,
        cx,
    )
}

pub fn agents_new_session(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_opened(
        "docs",
        |page, _, cx| page.show_session("docs", None, cx),
        window,
        cx,
    )
}

pub fn agents_chat(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_opened(
        "docs",
        |page, _, cx| page.show_session("docs", Some("thread-docs-1"), cx),
        window,
        cx,
    )
}
