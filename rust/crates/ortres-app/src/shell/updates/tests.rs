use core::prelude::v1::test;

use super::*;

#[derive(Default)]
struct Calls {
    log: Vec<Callback>,
}

impl Callbacks for Calls {
    fn dispatch(&mut self, callback: Callback) {
        self.log.push(callback);
    }
}

fn desktop_with(status: &str) -> Desktop {
    Desktop {
        enabled: true,
        status: status.into(),
        ..Desktop::default()
    }
}

#[test]
fn desktop_action_follows_download_install_and_error_rules() {
    let mut fixture = load_fixture();
    assert_eq!(Screen::new(fixture.clone()).action(), Action::Download);
    fixture.desktop = Some(Desktop {
        downloaded_version: Some("1".into()),
        ..desktop_with("downloaded")
    });
    assert_eq!(Screen::new(fixture.clone()).action(), Action::Install);
    fixture.desktop = Some(Desktop {
        downloaded_version: Some("1".into()),
        error_context: Some("install".into()),
        ..desktop_with("error")
    });
    assert_eq!(Screen::new(fixture.clone()).action(), Action::Install);
    fixture.desktop = Some(Desktop {
        downloaded_version: Some("1".into()),
        error_context: Some("download".into()),
        ..desktop_with("error")
    });
    assert_eq!(Screen::new(fixture.clone()).action(), Action::None);
    fixture.desktop = Some(Desktop {
        available_version: Some("2".into()),
        error_context: Some("download".into()),
        ..desktop_with("error")
    });
    assert_eq!(Screen::new(fixture.clone()).action(), Action::Download);
    fixture.desktop = Some(desktop_with("downloading"));
    let screen = Screen::new(fixture);
    assert!(screen.button_disabled());
    assert_eq!(screen.action(), Action::None);
}

#[test]
fn tooltips_cover_versions_percent_retry_failures_and_track() {
    let mut fixture = load_fixture();
    let screen = Screen::new(fixture.clone());
    assert_eq!(screen.button_tooltip(), "Update 0.2.11 ready to download");
    fixture.desktop = Some(desktop_with("downloading"));
    fixture.desktop.as_mut().unwrap().download_percent = Some(42.9);
    assert_eq!(
        Screen::new(fixture.clone()).button_tooltip(),
        "Downloading update (42%)"
    );
    fixture.desktop.as_mut().unwrap().download_percent = None;
    assert_eq!(
        Screen::new(fixture.clone()).button_tooltip(),
        "Downloading update"
    );
    fixture.desktop = Some(Desktop {
        available_version: None,
        ..desktop_with("available")
    });
    assert_eq!(
        Screen::new(fixture.clone()).button_tooltip(),
        "Update available ready to download"
    );
    fixture.desktop = Some(Desktop {
        downloaded_version: Some("0.2.11".into()),
        ..desktop_with("downloaded")
    });
    assert_eq!(
        Screen::new(fixture.clone()).button_tooltip(),
        "Update 0.2.11 downloaded. Click to restart and install."
    );
    fixture.desktop = Some(Desktop {
        downloaded_version: Some("0.2.11".into()),
        error_context: Some("install".into()),
        ..desktop_with("downloaded")
    });
    assert_eq!(
        Screen::new(fixture.clone()).button_tooltip(),
        "Install failed for 0.2.11. Click to retry."
    );
    fixture.desktop = Some(Desktop {
        not_applied_version: Some("0.2.11".into()),
        downloaded_version: Some("0.2.11".into()),
        ..desktop_with("available")
    });
    assert_eq!(
        Screen::new(fixture.clone()).button_tooltip(),
        "Update 0.2.11 did not apply. Click to retry."
    );
    fixture.desktop = Some(Desktop {
        available_version: Some("0.2.11".into()),
        error_context: Some("download".into()),
        ..desktop_with("error")
    });
    assert_eq!(
        Screen::new(fixture.clone()).button_tooltip(),
        "Download failed for 0.2.11. Click to retry."
    );
    fixture.desktop = Some(desktop_with("error"));
    assert_eq!(
        Screen::new(fixture.clone()).button_tooltip(),
        "Update failed"
    );
    fixture.desktop = Some(desktop_with("up-to-date"));
    assert_eq!(Screen::new(fixture).button_tooltip(), "Up to date");
}

#[test]
fn confirmation_release_urls_and_arch_warning() {
    let mut fixture = load_fixture();
    let screen = Screen::new(fixture.clone());
    assert!(
        screen
            .install_confirmation()
            .starts_with("Install update 0.2.11 and restart Ortres?")
    );
    assert_eq!(
        screen.release_url().as_deref(),
        Some("https://github.com/SOLLBAI/Ortres/releases/tag/v0.2.11")
    );
    assert!(!screen.arm64_intel_warning());
    assert_eq!(
        screen.arch_warning_description(),
        "This install is using the correct architecture."
    );
    fixture.desktop.as_mut().unwrap().app_arch = Some("x64".into());
    assert!(Screen::new(fixture.clone()).arm64_intel_warning());
    assert!(
        Screen::new(fixture.clone())
            .arch_warning_description()
            .contains("Download the available update")
    );
    fixture.desktop.as_mut().unwrap().status = "downloaded".into();
    fixture.desktop.as_mut().unwrap().downloaded_version = Some("0.2.11".into());
    assert!(
        Screen::new(fixture)
            .arch_warning_description()
            .contains("Restart to install")
    );
    assert_eq!(Screen::release_notes_days(0), "today");
    assert_eq!(Screen::release_notes_days(3), "3d ago");
}

#[test]
fn disabled_reason_managed_denial_wins_and_check_blocked() {
    let mut fixture = load_fixture();
    fixture.desktop.as_mut().unwrap().managed_denial = Some("Managed by IT".into());
    let screen = Screen::new(fixture.clone());
    assert_eq!(screen.disabled_reason().as_deref(), Some("Managed by IT"));
    assert_eq!(
        screen.idle_tooltip(),
        ("Updates unavailable".into(), Some("Managed by IT".into()))
    );
    fixture.desktop.as_mut().unwrap().managed_denial = None;
    fixture.desktop.as_mut().unwrap().enabled = false;
    fixture.desktop.as_mut().unwrap().message = Some("  Off  ".into());
    assert_eq!(
        Screen::new(fixture.clone()).disabled_reason().as_deref(),
        Some("Off")
    );
    fixture.desktop.as_mut().unwrap().message = None;
    assert_eq!(
        Screen::new(fixture.clone()).disabled_reason().as_deref(),
        Some("Automatic updates are not available in this build.")
    );
    assert!(!Screen::new(fixture.clone()).can_check());
    let mut screen = Screen::new(load_fixture());
    assert!(screen.can_check());
    let mut calls = Calls::default();
    screen.press_main(&mut calls);
    assert_eq!(calls.log, vec![Callback::Download]);
    screen.fixture.desktop.as_mut().unwrap().status = "idle".into();
    screen.press_main(&mut calls);
    assert_eq!(calls.log.last(), Some(&Callback::Check));
    screen.fixture.desktop.as_mut().unwrap().status = "downloaded".into();
    screen.fixture.desktop.as_mut().unwrap().downloaded_version = Some("0.2.11".into());
    screen.press_main(&mut calls);
    assert!(screen.fixture.confirm_open);
    screen.cancel_install();
    assert!(!screen.fixture.confirm_open);
    screen.press_main(&mut calls);
    assert_eq!(calls.log.len(), 2);
    screen.confirm_install(&mut calls);
    assert_eq!(calls.log.last(), Some(&Callback::Install("0.2.11".into())));
}

#[test]
fn plan_skips_hosted_remote_and_same_version_and_reports_reasons() {
    let mut screen = Screen::new(load_fixture());
    let plan = screen.plan("0.2.11");
    assert_eq!(plan.targets.len(), 1);
    assert_eq!(plan.targets[0].environment_id, "env-1");
    assert_eq!(plan.skipped.len(), 1);
    assert_eq!(plan.skipped[0].environment_id, "env-2");
    assert_eq!(plan.skipped[0].reason, "not connected");
    assert_eq!(plan.summary, "Update 1 server and 2 providers");
    assert_eq!(plan.provider_count, 2);
    screen.fixture.machines[1].connected = true;
    screen.fixture.machines[1].server_version = "0.2.11".into();
    assert_eq!(screen.plan("0.2.11").skipped.len(), 0);
    screen.fixture.machines[1].server_version = "0.2.9".into();
    screen.fixture.machines[1].turned_off = true;
    assert_eq!(screen.plan("0.2.11").skipped[0].reason, "turned off");
    screen.fixture.machines[1].turned_off = false;
    screen.fixture.machines[1].server_version = "0.0.0-preview.1".into();
    assert_eq!(
        screen.plan("0.2.11").skipped[0].reason,
        "runs a preview build"
    );
    screen.fixture.machines[1].server_version = "0.2.9".into();
    screen.fixture.machines[1].can_maintain = false;
    assert_eq!(screen.plan("0.2.11").skipped[0].reason, "no permission");
    screen.fixture.machines[1].can_maintain = true;
    screen.fixture.machines[1].managed_updates_denied = Some("Policy".into());
    assert_eq!(screen.plan("0.2.11").skipped[0].reason, "Policy");
    let rows = screen.plan_rows(&screen.plan("0.2.11"));
    assert!(rows.iter().any(|r| r.app == Some("server")));
    let mut fixture = load_fixture();
    fixture.local_version = Some("0.2.11".into());
    let screen = Screen::new(fixture);
    let plan = screen.plan("0.2.11");
    assert_eq!(plan.summary, "Update this app, 1 server, and 2 providers");
    assert_eq!(plan.rows[0].app, Some("this-app"));
    assert_eq!(screen.plan_title(&plan), "Update 3 machines?");
}

#[test]
fn targets_sentence_all_combinations() {
    assert_eq!(
        targets_sentence(false, true, 1, 1).as_deref(),
        Some("Update this app, 1 server, and 1 provider")
    );
    assert_eq!(
        targets_sentence(true, true, 2, 0).as_deref(),
        Some("Updated this app and 2 servers")
    );
    assert_eq!(
        targets_sentence(false, false, 2, 1).as_deref(),
        Some("Update 2 servers and 1 provider")
    );
    assert_eq!(
        targets_sentence(true, false, 0, 2).as_deref(),
        Some("Updated 2 providers")
    );
    assert_eq!(targets_sentence(false, false, 0, 0), None);
}

#[test]
fn capsule_phases_slow_failed_retry_and_finish() {
    let mut fixture = load_fixture();
    let mut screen = Screen::new(fixture.clone());
    let capsule = screen.capsule().unwrap();
    assert_eq!(capsule.label, "0 of 1 updated");
    assert_eq!(capsule.action, None);
    fixture.run.as_mut().unwrap().phase = "countdown".into();
    fixture.run.as_mut().unwrap().restart_at = Some(5200);
    fixture.now = 2000;
    let capsule = Screen::new(fixture.clone()).capsule().unwrap();
    assert_eq!(capsule.label, "Restart in 4s");
    assert_eq!(capsule.action, Some("later"));
    fixture.run.as_mut().unwrap().phase = "installing".into();
    assert_eq!(
        Screen::new(fixture.clone()).capsule().unwrap().label,
        "Restarting…"
    );
    fixture.run.as_mut().unwrap().phase = "servers".into();
    fixture.now = 1000 + 180_000;
    let capsule = Screen::new(fixture.clone()).capsule().unwrap();
    assert_eq!(capsule.tone, "slow");
    assert_eq!(capsule.slow, Some(("restarting".into(), "3m".into())));
    fixture.now = 2000;
    fixture.run.as_mut().unwrap().machines[0].result = Some("failed".into());
    fixture.run.as_mut().unwrap().machines[0].handed_off_version = None;
    let capsule = Screen::new(fixture.clone()).capsule().unwrap();
    assert_eq!(capsule.tone, "failed");
    assert_eq!(capsule.label, "This machine failed");
    assert_eq!(capsule.action, Some("retry"));
    fixture.run.as_mut().unwrap().track_switch = true;
    assert_eq!(
        Screen::new(fixture.clone()).capsule().unwrap().action,
        Some("dismiss")
    );
    fixture.run.as_mut().unwrap().machines[0].result = Some("done".into());
    assert_eq!(
        Screen::new(fixture.clone()).capsule().unwrap().label,
        "1 of 1 updated"
    );
    screen.fixture.run = fixture.run.clone();
    screen.fixture.run.as_mut().unwrap().machines[0].result = Some("done".into());
    screen.finished_run();
    assert!(screen.fixture.run.is_none());
}

#[test]
fn capsule_actions_and_errors_copy_server_and_state_views() {
    let mut screen = Screen::new(load_fixture());
    let mut calls = Calls::default();
    screen.start_update_all(&mut calls);
    assert_eq!(calls.log, vec![Callback::UpdateEverything]);
    screen.report_palette_error("check", None);
    assert_eq!(
        screen.palette_error.as_deref(),
        Some("Could not check for updates: Update check failed.")
    );
    screen.report_palette_error("update-all", Some("boom"));
    assert_eq!(
        screen.palette_error.as_deref(),
        Some("Could not update everything: boom")
    );
    screen.report_copy_result(false, false, true, false);
    assert_eq!(
        screen.copying_error.as_deref(),
        Some("Clipboard API is unavailable while copying update command.")
    );
    screen.copy_result(true, true, &mut calls);
    assert!(screen.copying_error.is_none());
    screen.copy_result(false, true, &mut calls);
    assert!(matches!(calls.log.last(), Some(Callback::CopyFailed(_))));
    let machine = screen.fixture.machines[0].clone();
    screen.server_action(&machine, "0.2.11", &mut calls);
    assert_eq!(
        calls.log.last(),
        Some(&Callback::ServerUpdate("env-1".into()))
    );
    screen.fixture.machines[0].managed_updates_denied = Some("No".into());
    screen.server_action(&screen.fixture.machines[0].clone(), "0.2.11", &mut calls);
    assert_eq!(screen.palette_error.as_deref(), Some("No"));
    screen.error = Some("down".into());
    screen.fixture.connection = "failed".into();
    screen.retry_load(&mut calls);
    assert!(screen.error.is_none());
    for (mutate, expected) in [
        (
            Box::new(|f: &mut Fixture| f.connection = "loading".into())
                as Box<dyn Fn(&mut Fixture)>,
            ViewState::Loading,
        ),
        (
            Box::new(|f| f.connection = "disconnected".into()),
            ViewState::Disconnected,
        ),
        (
            Box::new(|f| f.can_maintain = false),
            ViewState::NoPermission,
        ),
    ] {
        let mut fixture = load_fixture();
        mutate(&mut fixture);
        assert_eq!(Screen::new(fixture).view_state(), expected);
    }
    let mut fixture = load_fixture();
    fixture.desktop.as_mut().unwrap().enabled = false;
    fixture.desktop.as_mut().unwrap().status = "disabled".into();
    fixture.machines.clear();
    assert_eq!(Screen::new(fixture).view_state(), ViewState::Disabled);
}

#[test]
fn long_plan_only_draws_visible_rows() {
    let mut fixture = load_fixture();
    for n in 0..2000 {
        let mut machine = fixture.machines[0].clone();
        machine.environment_id = format!("env-{n}");
        machine.label = format!("Machine {n}");
        machine.server_version = "0.2.9".into();
        fixture.machines.push(machine);
    }
    let screen = Screen::new(fixture);
    let plan = screen.plan("0.2.11");
    assert!(plan.rows.len() > VISIBLE_ROWS);
    assert_eq!(screen.plan_rows(&plan).len(), VISIBLE_ROWS);
}

#[test]
fn strings_match_web_sources() {
    let checks = [
        (
            "desktopUpdate.logic.ts",
            "Download failed for {version}. Click to retry.",
        ),
        (
            "desktopUpdate.logic.ts",
            "Automatic updates are not available in this build.",
        ),
        (
            "desktopUpdate.logic.ts",
            "This Mac has Apple Silicon, but Ortres is still running the Intel build under Rosetta.",
        ),
        (
            "sidebar/updateEverything.logic.ts",
            "Update this app and {servers, plural, one {{servers} server} other {{servers} servers}}",
        ),
        ("sidebar/updateEverything.logic.ts", "Restart in {seconds}s"),
        ("sidebar/SidebarUpdateCapsule.tsx", "Restart to update"),
        ("sidebar/SidebarUpdateReleaseNotes.tsx", "What's changed"),
        ("sidebar/UpdateEverythingDialog.tsx", "Checking for more…"),
        ("ServerUpdateAction.tsx", "Server update failed."),
    ];
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../../apps/web/src/components");
    if !root.join("desktopUpdate.logic.ts").exists() {
        return;
    }
    for (file, text) in checks {
        let source = std::fs::read_to_string(root.join(file)).unwrap();
        assert!(source.contains(text), "string no longer matches {file}");
    }
}
