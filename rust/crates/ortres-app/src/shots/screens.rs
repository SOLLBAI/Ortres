//! Pictures of the screens that draw themselves, each on the data recorded in its folder.

use std::sync::Arc;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_app::screens;
use ortres_app::theme::Theme;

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

recorded!(
    settings_about,
    settings::about,
    AboutScreen,
    AboutModel,
    Arc::new(|_| {})
);
recorded!(
    settings_access,
    settings::access,
    AccessScreen,
    AccessModel,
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
    settings_appearance,
    settings::appearance,
    AppearanceScreen,
    AppearanceModel,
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
    settings_projects,
    settings::projects,
    ProjectsScreen,
    ProjectsModel,
    Arc::new(|_| {})
);
recorded!(
    settings_scheduled_tasks,
    settings::scheduled_tasks,
    ScheduledTasksScreen,
    ScheduledTasksModel,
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
recorded!(
    usage,
    usage,
    UsageScreen,
    UsageModel,
    Arc::new(|_| screens::usage::ActionOutcome::Success),
    Arc::new(|| {})
);
recorded!(
    add_project,
    add_project,
    AddProjectScreen,
    AddProjectModel,
    Arc::new(|_| screens::add_project::ActionOutcome::Success)
);
recorded!(
    welcome,
    welcome,
    WelcomeScreen,
    WelcomeModel,
    Arc::new(|_| screens::welcome::ActionOutcome::Success)
);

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

pub fn issue_detail(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    let theme = theme.clone();
    cx.new(|cx| screens::issues::detail::IssueScreen::recorded(theme, window, cx))
        .into()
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

macro_rules! panel {
    ($name:ident, $shown:ident) => {
        pub fn $name(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
            use screens::thread::panel::recorded::{Shown, panel};
            panel(Shown::$shown, window, cx)
        }
    };
}

panel!(panel_empty, Empty);
panel!(panel_diff, Diff);
panel!(panel_diff_split, SplitDiff);
panel!(panel_files, Files);
panel!(panel_text, Text);
panel!(panel_table, Table);
panel!(panel_notebook, Notebook);
panel!(panel_picture, Picture);
panel!(panel_document, Document);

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
