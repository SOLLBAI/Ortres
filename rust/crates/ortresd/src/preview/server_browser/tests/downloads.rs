#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;

use pretty_assertions::assert_eq;

use super::*;

/// The next download the viewer is offered.
async fn offered_download(viewer: &ServerBrowserViewer) -> Value {
    shown(&next_output(viewer, "download").await)
}

/// Windows has no file modes, so there is nothing to compare there.
#[cfg_attr(not(unix), allow(unused_variables))]
fn assert_mode(path: &Path, expected: u32) {
    #[cfg(unix)]
    {
        let metadata = std::fs::metadata(path).expect("the file");
        assert_eq!(metadata.permissions().mode() & 0o777, expected);
    }
}

#[tokio::test]
async fn an_initial_download_stays_available_after_preview_open_reports_the_navigation_error() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let url = "http://localhost:1337/report.csv";
        let released = Deferred::new();
        let releasing = Arc::clone(&released);
        harness.world.navigate_first_with(move |page| {
            let download = FakeDownload::of("report.csv", url, b"a,b".to_vec());
            page.emit(PageEvent::Download(Arc::new(FakeDownload {
                file_name: download.file_name.clone(),
                url: download.url.clone(),
                save_as: Arc::clone(&download.save_as),
                delete: Arc::new(move || {
                    releasing.resolve(());
                    async { Ok(()) }.boxed()
                }),
            })));
            async { Err(js_failure("Error", "page.goto: Download is starting")) }.boxed()
        });
        let input = json!({ "url": url, "reuseExistingTab": false, "open": false });
        let error = harness.call(Operation::Open, input).err().await;
        assert!(error.message().contains("Download is starting"));
        released.wait().await;
        let sessions = harness.sessions();
        assert_eq!(sessions.len(), 2);
        let mut others = sessions.iter().filter(|session| session.tab_id != tab_id);
        let download_tab = &others.next().expect("the download's tab").tab_id;
        let status = harness.status(download_tab).await;
        let downloads = status["downloads"].as_array().expect("downloads");
        assert_eq!(downloads.len(), 1);
        assert_matches(
            &downloads[0],
            &json!({ "fileName": "report.csv", "sizeBytes": 3 }),
        );
        let path = downloads[0]["path"].as_str().expect("a path");
        assert_eq!(std::fs::read_to_string(path).expect("the file"), "a,b");
    })
    .await;
}

#[tokio::test]
async fn a_tab_opened_to_a_file_the_browser_cannot_show_reports_the_file_to_download() {
    in_time(async {
        let harness = Harness::new().await;
        let mut events = harness.manager.subscribe_events();
        let tab_id = harness.person_opens(None).tab_id;
        let viewer = harness.attach(&tab_id, true).await;
        let page = harness.world.page(0);
        let pdf = "https://example.com/paper.pdf";
        page.emit(PageEvent::RequestFailed(
            page.request(pdf, "net::ERR_ABORTED"),
        ));
        let (saved, written) = (Deferred::new(), Deferred::new());
        let (saving, finished) = (Arc::clone(&saved), Arc::clone(&written));
        let cleaning = Arc::clone(&page);
        page.emit(PageEvent::Download(Arc::new(FakeDownload {
            file_name: "paper.pdf".to_owned(),
            url: pdf.to_owned(),
            save_as: Arc::new(move |path| {
                saving.resolve(path);
                finished.wait().map(Ok).boxed()
            }),
            delete: Arc::new(move || {
                // A new navigation during cleanup must not erase the settled download status.
                let next = cleaning.request("https://example.com/next", "");
                cleaning.emit(PageEvent::Request(next));
                async { Ok(()) }.boxed()
            }),
        })));
        std::fs::write(saved.wait().await, "%PDF").expect("the file is written");
        written.resolve(());
        let mut offered = None;
        event_where(&mut events, |event| match event {
            PreviewEvent::Failed { url, download, .. } if url == pdf => {
                offered = download;
                None
            }
            PreviewEvent::Navigated { snapshot, .. } => match snapshot.nav_status {
                PreviewNavStatus::Loading { url, .. } => {
                    (url == "https://example.com/next").then_some(())
                }
                _ => None,
            },
            _ => None,
        })
        .await;
        assert_eq!(offered.expect("the file").file_name, "paper.pdf");
        assert!(!tags(&drain(&viewer)).contains(&"download"));
    })
    .await;
}

#[tokio::test]
async fn a_page_download_is_saved_offered_to_the_controller_and_listed_for_the_agent() {
    for delete_fails in [false, true] {
        in_time(async {
            let (harness, tab_id) = Harness::ready().await;
            let page = harness.world.page(0);
            let viewer = harness.attach(&tab_id, true).await;
            viewer.input(json!({ "type": "takeControl" })).await;
            drain(&viewer);
            let original = harness.dir.join("chromium-download");
            std::fs::write(&original, "a,b").expect("the original");
            let released = Deferred::new();
            let (source, removing) = (original.clone(), original.clone());
            let releasing = Arc::clone(&released);
            page.emit(PageEvent::Download(Arc::new(FakeDownload {
                file_name: "report.csv".to_owned(),
                url: "data:text/csv;charset=\"a,b\",a b'c".to_owned(),
                save_as: Arc::new(move |path| {
                    let copied = std::fs::copy(&source, path).map(drop);
                    async move { copied }.boxed()
                }),
                delete: Arc::new(move || {
                    let deleted = if delete_fails {
                        Err(js_failure("Error", "context closed"))
                    } else {
                        std::fs::remove_file(&removing).expect("the original is there");
                        Ok(())
                    };
                    releasing.resolve(());
                    async move { deleted }.boxed()
                }),
            })));
            let offered = offered_download(&viewer).await;
            assert_matches(
                &offered,
                &json!({ "fileName": "report.csv", "sizeBytes": 3 }),
            );
            released.wait().await;
            assert_eq!(original.exists(), delete_fails);
            let id = offered["id"].as_str().expect("an id");
            let file = harness
                .browser
                .open_download(THREAD, &tab_id, id)
                .expect("the download");
            assert_eq!(file.file_name, "report.csv");
            let contents = std::fs::read_to_string(&file.path).expect("the file");
            assert_eq!(contents, "a,b");
            assert_mode(&file.path, 0o600);
            let status = harness.status(&tab_id).await;
            let downloads = status["downloads"].as_array().expect("downloads");
            assert_eq!(downloads.len(), 1);
            assert_matches(
                &downloads[0],
                &json!({ "fileName": "report.csv", "sizeBytes": 3, "url": "data:text/csv,…" }),
            );
            let guessed = harness.browser.open_download(THREAD, &tab_id, "guess");
            assert_eq!(guessed, None);

            let folder = file.path.parent().expect("a folder");
            #[cfg(unix)]
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o755))
                .expect("the mode changes");
            let again = "https://example.test/again.csv";
            let download = FakeDownload::of("again.csv", again, b"c".to_vec());
            page.emit(PageEvent::Download(download));
            offered_download(&viewer).await;
            assert_mode(folder, 0o700);
        })
        .await;
    }
}

#[tokio::test]
async fn a_rejected_download_releases_the_original_and_keeps_no_saved_copy() {
    for outcome in ["save failed", "oversized"] {
        in_time(async {
            let (harness, tab_id) = Harness::ready().await;
            let original = harness.dir.join("chromium-download");
            std::fs::write(&original, "a,b").expect("the original");
            let (saved, released) = (Deferred::new(), Deferred::new());
            let (source, removing) = (original.clone(), original.clone());
            let (saving, releasing) = (Arc::clone(&saved), Arc::clone(&released));
            let download = FakeDownload {
                file_name: "report.csv".to_owned(),
                url: "blob:http://localhost:5173/1".to_owned(),
                save_as: Arc::new(move |path| {
                    saving.resolve(path.clone());
                    let answer = std::fs::copy(&source, &path).and_then(|_| {
                        if outcome == "save failed" {
                            return Err(std::io::Error::other("save interrupted"));
                        }
                        // A sparse file exercises the size limit without writing a GiB of data.
                        let file = std::fs::OpenOptions::new().write(true).open(&path)?;
                        file.set_len(1024 * 1024 * 1024 + 1)
                    });
                    async move { answer }.boxed()
                }),
                delete: Arc::new(move || {
                    std::fs::remove_file(&removing).expect("the original is there");
                    releasing.resolve(());
                    async { Ok(()) }.boxed()
                }),
            };
            let page = harness.world.page(0);
            page.emit(PageEvent::Download(Arc::new(download)));
            released.wait().await;
            assert!(!original.exists());
            assert!(!saved.wait().await.exists(), "{outcome}");
            assert_eq!(harness.status(&tab_id).await["downloads"], json!([]));
        })
        .await;
    }
}

#[tokio::test]
async fn a_restarted_server_removes_the_previous_runs_downloads_and_keeps_its_profiles() {
    in_time(async {
        let dir = tempfile::tempdir().expect("a folder");
        let browser_dir = dir.path().join("userdata/server-browser");
        let previous_tab = browser_dir.join("downloads/previous-tab");
        let profile = browser_dir.join("profiles/default");
        std::fs::create_dir_all(&previous_tab).expect("the tab's folder");
        std::fs::create_dir_all(&profile).expect("the profile");
        std::fs::write(previous_tab.join("report.csv"), "a,b").expect("a download");
        std::fs::write(profile.join("Preferences"), "{}").expect("the preferences");

        let _harness = Harness::start(dir.path(), true).await;

        assert!(!previous_tab.exists());
        let kept = std::fs::read_to_string(profile.join("Preferences"));
        assert_eq!(kept.expect("the preferences"), "{}");
    })
    .await;
}

#[tokio::test]
async fn a_tab_showing_a_data_page_reports_its_url_without_the_content() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let sibling = harness.call(Operation::Open, opening(json!({})));
        let sibling = sibling.by("agent-b").ok().await["tabId"].clone();
        let options = NavigationOptions {
            wait_until: "load",
            timeout: 0.0,
        };
        let secret = "data:text/html,<p>SIBLING-SECRET</p>";
        let page = harness.world.page(1);
        page.goto(secret, options).await.expect("the page loads");
        let mut events = harness.manager.subscribe_events();
        let secret = "data:text/html,<p>SECRET-KEY</p>";
        let page = harness.world.page(0);
        page.goto(secret, options).await.expect("the page loads");
        let shown = navigated(&mut events, &tab_id, |status| {
            matches!(status, PreviewNavStatus::Success { .. })
        })
        .await;
        let status = harness.status(&tab_id).await;
        let hidden = "data:text/html,…";
        let shown = serde_json::to_value(shown).expect("a status is JSON");
        assert_eq!(shown["url"], hidden);
        assert_eq!(status["url"], hidden);
        let tabs = status["tabs"].as_array().expect("tabs");
        for listed in [json!(tab_id), sibling] {
            let mut tabs = tabs.iter();
            let tab = tabs.find(|tab| tab["tabId"] == listed).expect("the tab");
            assert_eq!(tab["url"], hidden);
        }
        let reported = format!("{shown}{status}");
        assert!(!reported.contains("SECRET"), "{reported}");
    })
    .await;
}
