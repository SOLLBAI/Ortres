//! Pictures of the screens that draw themselves, each on the data recorded in its folder.

use std::sync::Arc;

use gpui_kit::*;
use ortres_app::screens;
use ortres_app::theme::Theme;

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
    settings_diffs,
    settings::diffs,
    DiffsScreen,
    DiffsModel,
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
    settings_archived,
    settings::archived,
    ArchivedScreen,
    ArchivedModel,
    Arc::new(|_, _| screens::settings::archived::ActionOutcome::Success),
    Arc::new(|| {})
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
    settings_integrations,
    settings::integrations,
    IntegrationsScreen,
    IntegrationsModel,
    Arc::new(|_| screens::settings::integrations::ActionOutcome::Success),
    Arc::new(|| {})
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

pub fn settings_labs(theme: &Theme, _: &mut Window, cx: &mut App) -> AnyView {
    use screens::settings::labs::{LabsModel, LabsScreen, Page};
    let theme = theme.clone();
    cx.new(|_| {
        LabsScreen::new(
            theme,
            Page::Labs,
            LabsModel::recorded(),
            Arc::new(|_| {}),
            Arc::new(|_| {}),
        )
    })
    .into()
}

pub fn settings_source_control(theme: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    use screens::settings::source_control::{
        ActionOutcome, SourceControlModel, SourceControlScreen,
    };
    let theme = theme.clone();
    cx.new(|cx| {
        SourceControlScreen::new(
            theme,
            SourceControlModel::recorded(),
            Arc::new(|_| ActionOutcome::Success),
            Arc::new(|| {}),
            window,
            cx,
        )
    })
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

pub fn agents_tasks(_: &Theme, window: &mut Window, cx: &mut App) -> AnyView {
    agents_page(Some("team-shop"), "tasks", false, window, cx)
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
