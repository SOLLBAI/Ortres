use pretty_assertions::assert_eq;

use super::*;
use crate::device::device_service::test_hosts::Logged;

fn report(profiles: &[BrowserProfile], default_profile_id: &str) -> PreviewReportProfilesInput {
    PreviewReportProfilesInput {
        profiles: profiles.to_vec(),
        default_profile_id: default_profile_id.to_owned(),
        recording_frame_rate: None,
    }
}

fn listed(profile: &BrowserProfile) -> Value {
    json!({ "id": profile.id, "name": profile.name })
}

/// The profiles every status lists before the reported ones.
fn built_in() -> Vec<Value> {
    vec![
        json!({ "id": "default", "name": "Default" }),
        json!({ "id": "incognito", "name": "Incognito", "incognito": true }),
    ]
}

impl Harness {
    fn open_with(&self, profile_id: &str) -> Call {
        let input = opening(json!({ "profileId": profile_id }));
        self.call(Operation::Open, input)
    }

    fn requested(&self) -> Vec<(String, bool)> {
        std::mem::take(&mut self.world.state().context_requests)
    }
}

#[tokio::test]
async fn preview_open_picks_a_reported_profile_by_id_or_name_and_defaults_to_the_reported_one() {
    in_time(async {
        let harness = Harness::new().await;
        let work = profile("profile-work", "Work");
        let reporter = harness.browser.profile_reporter();
        reporter.report(report(std::slice::from_ref(&work), &work.id)).await;
        let by_default = harness.call(Operation::Open, opening(json!({}))).ok().await;
        let by_name = harness.open_with("WORK").ok().await;
        let by_id = harness.open_with("incognito").ok().await;
        let profile_of = |opened: &Value| {
            let tab_id = opened["tabId"].as_str().expect("a tab id");
            harness.session(tab_id).expect("the tab").profile_id
        };
        assert_eq!(profile_of(&by_default).as_deref(), Some("profile-work"));
        assert_eq!(profile_of(&by_name).as_deref(), Some("profile-work"));
        assert_eq!(profile_of(&by_id).as_deref(), Some("incognito"));
        assert_eq!(
            harness.requested(),
            [
                ("profile-work".to_owned(), false),
                ("profile-work".to_owned(), false),
                ("incognito".to_owned(), true),
            ]
        );
        let mut profiles = built_in();
        profiles.push(listed(&work));
        assert_matches(
            &by_default,
            &json!({ "defaultProfileId": "profile-work", "profiles": profiles }),
        );
        let unknown = harness.open_with("Personal").err().await;
        assert_eq!(unknown.tag, Tag::PreviewAutomationExecutionError);
        assert_eq!(
            unknown.reason.as_deref(),
            Some(
                "No browser profile is named \"Personal\". Use one of: Default (id default), Incognito (id incognito), Work (id profile-work)."
            )
        );
    })
    .await;
}

/// The TypeScript case holds the first save at its temp-file cleanup; here the test holds the lock
/// every save takes.
#[tokio::test]
async fn an_agent_opens_a_reported_profile_after_a_restart_before_any_client_reports_again() {
    in_time(async {
        let dir = tempfile::tempdir().expect("a folder");
        let persistent = |name: String| profile(&format!("profile-{}", name.to_lowercase()), &name);
        // Together the two clients report more profiles than one report may hold.
        let client = |first: &str, letter: char| -> Vec<BrowserProfile> {
            let numbered = (0..12).map(|number| format!("{letter}{number}"));
            let names = std::iter::once(first.to_owned()).chain(numbered);
            names.map(persistent).collect()
        };
        let from_a = client("Work", 'A');
        let from_b = client("Shared", 'B');
        {
            let harness = Harness::start(dir.path(), true).await;
            let reporter_a = harness.browser.profile_reporter();
            let reporter_b = harness.browser.profile_reporter();
            let reporter_c = harness.browser.profile_reporter();
            reporter_a.report(report(&from_a, "profile-work")).await;
            let saving = harness.inner().save_profiles_lock.lock().await;
            let saving_b = tokio::spawn(reporter_b.report(report(&from_b, "profile-shared")));
            // C's save waits behind B's while the client that reported Work disconnects, as at
            // shutdown.
            let saving_c = tokio::spawn(reporter_c.report(report(&[], "profile-shared")));
            drop(reporter_a);
            let_tasks_run().await;
            drop(saving);
            saving_b.await.expect("B's report is saved");
            saving_c.await.expect("C's report is saved");
        }

        let harness = Harness::start(dir.path(), true).await;
        let restarted = harness.open_with("Work").ok().await;
        assert_eq!(harness.requested(), [("profile-work".to_owned(), false)]);
        let tabs = restarted["tabs"].as_array().expect("tabs");
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0]["profileId"], "profile-work");
        let mut profiles = built_in();
        profiles.extend(from_a.iter().chain(&from_b).map(listed));
        assert_matches(
            &restarted,
            &json!({ "defaultProfileId": "profile-shared", "profiles": profiles }),
        );
    })
    .await;
}

#[tokio::test]
async fn warns_at_startup_about_a_saved_profile_catalog_it_cannot_read_or_decode() {
    in_time(async {
        for (saved, warning) in [
            ("missing", None),
            ("empty", None),
            ("invalid", Some("ignoring invalid saved browser profiles")),
            ("unreadable", Some("failed to read saved browser profiles")),
        ] {
            let dir = tempfile::tempdir().expect("a folder");
            let folder = dir.path().join("userdata/server-browser");
            std::fs::create_dir_all(&folder).expect("the folder");
            let path = folder.join("reported-profiles.json");
            match saved {
                "empty" => std::fs::write(&path, "").expect("an empty file"),
                "invalid" => std::fs::write(&path, "{").expect("a broken file"),
                "unreadable" => std::fs::create_dir(&path).expect("a folder in its place"),
                _ => {}
            }
            let logged = Logged::default();
            let _logging = tracing::subscriber::set_default(logged.clone());
            Harness::start(dir.path(), true).await;
            let messages = lock(&logged.0).clone();
            let warnings: Vec<&str> = messages
                .lines()
                .filter(|line| line.contains("saved browser profiles"))
                .collect();
            assert_eq!(warnings.len(), usize::from(warning.is_some()), "{saved}");
            for (line, warning) in warnings.iter().zip(warning) {
                assert!(line.contains(warning), "{line}");
            }
        }
    })
    .await;
}

#[tokio::test]
async fn a_report_interrupted_while_an_earlier_save_holds_the_lock_is_still_saved() {
    in_time(async {
        let dir = tempfile::tempdir().expect("a folder");
        let work = profile("profile-work", "Work");
        let late = profile("profile-late", "Late");
        {
            let harness = Harness::start(dir.path(), true).await;
            let reporter = harness.browser.profile_reporter();
            let saving = harness.inner().save_profiles_lock.lock().await;
            let earlier =
                tokio::spawn(reporter.report(report(std::slice::from_ref(&work), &work.id)));
            // The client disconnects while its report waits for the save in progress.
            let waiting = tokio::spawn(reporter.report(report(&[work, late.clone()], &late.id)));
            let_tasks_run().await;
            waiting.abort();
            let_tasks_run().await;
            drop(saving);
            earlier.await.expect("the earlier report is saved");
            // The interrupted report asked for the lock before this does.
            drop(harness.inner().save_profiles_lock.lock().await);
        }

        let harness = Harness::start(dir.path(), true).await;
        let restarted = harness.open_with("Late").ok().await;
        assert_eq!(restarted["defaultProfileId"], late.id);
        let tabs = restarted["tabs"].as_array().expect("tabs");
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0]["profileId"], late.id);
    })
    .await;
}

#[tokio::test]
async fn profiles_reported_by_one_client_survive_another_clients_report() {
    in_time(async {
        let (harness, _) = Harness::ready().await;
        harness.requested();
        let work = profile("profile-work", "Work");
        let shared = profile("profile-shared", "Shared");
        let reporter_a = harness.browser.profile_reporter();
        let reporter_b = harness.browser.profile_reporter();
        let both = [work.clone(), shared.clone()];
        reporter_a.report(report(&both, &work.id)).await;
        reporter_b.report(report(std::slice::from_ref(&shared), &shared.id)).await;
        let mut profiles = built_in();
        profiles.extend(both.iter().map(listed));
        assert_matches(
            &harness.open_with(&work.id).ok().await,
            &json!({ "defaultProfileId": shared.id, "profiles": profiles }),
        );
        assert_eq!(harness.requested(), [(work.id.clone(), false)]);
        drop(reporter_b);
        let opened = harness.open_with(&work.id).ok().await;
        assert_eq!(opened["defaultProfileId"], work.id);
        reporter_a.report(report(std::slice::from_ref(&shared), &shared.id)).await;
        let removed = harness.open_with(&work.id).err().await;
        assert_eq!(removed.tag, Tag::PreviewAutomationExecutionError);
        assert_eq!(
            removed.reason.as_deref(),
            Some(
                "No browser profile is named \"profile-work\". Use one of: Default (id default), Incognito (id incognito), Shared (id profile-shared)."
            )
        );
    })
    .await;
}
