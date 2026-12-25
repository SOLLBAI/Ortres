use pretty_assertions::assert_eq;

use super::*;

/// A tab whose operating viewer has control.
async fn controlled() -> (Harness, String, ServerBrowserViewer) {
    let (harness, tab_id) = Harness::ready().await;
    let viewer = harness.attach(&tab_id, true).await;
    viewer.input(json!({ "type": "takeControl" })).await;
    (harness, tab_id, viewer)
}

fn open_chooser(harness: &Harness, chooser: &Arc<FakeChooser>) {
    let page = harness.world.page(0);
    page.open_file_chooser(Arc::clone(chooser) as Arc<dyn FileChooser>);
}

/// The id of the next picker offered, or closed, to the viewer.
async fn picker_id(viewer: &ServerBrowserViewer, tag: &str) -> String {
    let output = shown(&next_output(viewer, tag).await);
    output["id"].as_str().expect("an id").to_owned()
}

impl Harness {
    async fn answer(&self, tab_id: &str, chooser_id: &str, names: &[&str]) -> bool {
        let files = names.iter().map(|name| ChooserFile {
            name: (*name).to_owned(),
            mime_type: "text/csv".to_owned(),
            buffer: name.as_bytes().to_vec(),
        });
        self.browser
            .answer_file_chooser(AnswerFileChooserInput {
                thread_id: THREAD.to_owned(),
                tab_id: tab_id.to_owned(),
                chooser_id: chooser_id.to_owned(),
                files: files.collect(),
            })
            .await
    }
}

#[tokio::test]
async fn a_pages_file_picker_goes_to_the_controller_and_takes_its_uploaded_files() {
    in_time(async {
        let (harness, tab_id, viewer) = controlled().await;
        let chooser = FakeChooser::new(".csv");
        open_chooser(&harness, &chooser);
        let offered = shown(&next_output(&viewer, "fileChooser").await);
        assert_matches(&offered, &json!({ "multiple": false, "accept": ".csv" }));
        let id = offered["id"].as_str().expect("an id");
        let names = ["a.csv", "b.csv"];
        assert!(!harness.answer(&tab_id, "other", &names).await);
        assert!(harness.answer(&tab_id, id, &names).await);
        let set = lock(&chooser.files).clone();
        assert_eq!(set, [[("a.csv".to_owned(), b"a.csv".to_vec())]]);
        assert_eq!(picker_id(&viewer, "fileChooserClosed").await, id);
        assert!(!harness.answer(&tab_id, id, &names).await);
    })
    .await;
}

#[tokio::test]
async fn overlapping_file_pickers_keep_the_newer_offer_answerable() {
    in_time(async {
        let (harness, tab_id, viewer) = controlled().await;
        let accept: Arc<Deferred<Option<String>>> = Deferred::new();
        let first = FakeChooser::new("");
        *lock(&first.accept) = Some(accept.wait().map(Ok).boxed());
        let second = FakeChooser::new(".csv");
        open_chooser(&harness, &first);
        open_chooser(&harness, &second);
        accept.resolve(Some(".txt".to_owned()));
        next_output(&viewer, "fileChooser").await;
        let offered = shown(&next_output(&viewer, "fileChooser").await);
        assert_eq!(offered["accept"], ".csv");
        let id = offered["id"].as_str().expect("an id");
        assert!(harness.answer(&tab_id, id, &["a.csv"]).await);
        assert!(lock(&first.files).is_empty());
        assert_eq!(lock(&second.files).len(), 1);
    })
    .await;
}

#[tokio::test]
async fn a_detached_file_picker_stays_open_across_same_document_navigation() {
    in_time(async {
        let (harness, tab_id, viewer) = controlled().await;
        let chooser = FakeChooser::new("");
        let probe = Deferred::new();
        chooser.answer_probe(async { Ok(true) }.boxed());
        chooser.answer_probe(probe.wait().map(Ok).boxed());
        open_chooser(&harness, &chooser);
        let id = picker_id(&viewer, "fileChooser").await;

        harness.world.page(0).navigated();
        chooser.probed(2).await;
        probe.resolve(true);
        let_tasks_run().await;
        viewer.input(json!({ "type": "releaseControl" })).await;
        let released = drain(&viewer);
        assert!(!tags(&released).contains(&"fileChooserClosed"));
        let control = released.iter().rfind(|output| output["_tag"] == "control");
        assert_ne!(control.expect("control changed")["controller"], "you");
        viewer.input(json!({ "type": "takeControl" })).await;
        while shown(&next_output(&viewer, "control").await)["controller"] != "you" {}

        assert!(harness.answer(&tab_id, &id, &["a.csv"]).await);
    })
    .await;
}

#[tokio::test]
async fn a_file_picker_closes_at_document_commit_before_dom_content_loaded() {
    for frame in ["main", "iframe"] {
        in_time(async {
            let (harness, tab_id, viewer) = controlled().await;
            let chooser = FakeChooser::new("");
            chooser.answer_probe(async { Ok(true) }.boxed());
            let destroyed = js_failure("Error", "Execution context was destroyed");
            chooser.answer_probe(async { Err(destroyed) }.boxed());
            open_chooser(&harness, &chooser);
            let id = picker_id(&viewer, "fileChooser").await;

            let page = harness.world.page(0);
            if frame == "main" {
                page.navigated();
            } else {
                page.emit(PageEvent::FrameNavigated(harness.world.frame()));
            }
            assert_eq!(picker_id(&viewer, "fileChooserClosed").await, id);
            assert!(!harness.answer(&tab_id, &id, &["a.csv"]).await);
            assert!(lock(&chooser.files).is_empty());
        })
        .await;
    }
}

#[tokio::test]
async fn a_file_picker_closes_when_its_page_is_replaced_while_control_changes_hands() {
    in_time(async {
        let (harness, tab_id, first) = controlled().await;
        let chooser = FakeChooser::new("");
        let current = Deferred::new();
        chooser.answer_probe(async { Ok(true) }.boxed());
        chooser.answer_probe(current.wait().map(Ok).boxed());
        open_chooser(&harness, &chooser);
        picker_id(&first, "fileChooser").await;

        harness.world.page(0).navigated();
        chooser.probed(2).await;
        let second = harness.attach(&tab_id, true).await;
        first.input(json!({ "type": "releaseControl" })).await;
        second.input(json!({ "type": "takeControl" })).await;
        let reoffered = picker_id(&second, "fileChooser").await;
        current.resolve(false);
        assert_eq!(picker_id(&second, "fileChooserClosed").await, reoffered);
        assert_eq!(harness.status(&tab_id).await["fileChooser"], Value::Null);
    })
    .await;
}

#[tokio::test]
async fn a_file_picker_is_not_offered_after_its_document_changes_while_reading_accept() {
    in_time(async {
        let (harness, tab_id, _viewer) = controlled().await;
        let chooser = FakeChooser::new("");
        let accept: Arc<Deferred<Option<String>>> = Deferred::new();
        *lock(&chooser.accept) = Some(accept.wait().map(Ok).boxed());
        let current = Deferred::new();
        chooser.answer_probe(current.wait().map(Ok).boxed());
        open_chooser(&harness, &chooser);

        chooser.accept_read.wait().await;
        harness.world.page(0).navigated();
        accept.resolve(Some(String::new()));
        chooser.probed(1).await;
        current.resolve(false);
        let_tasks_run().await;
        assert_eq!(harness.status(&tab_id).await["fileChooser"], Value::Null);
    })
    .await;
}

#[tokio::test]
async fn only_the_current_controller_can_answer_a_file_picker() {
    in_time(async {
        let (harness, tab_id, first) = controlled().await;
        let chooser = FakeChooser::new("");
        open_chooser(&harness, &chooser);
        let id = picker_id(&first, "fileChooser").await;
        let second = harness.attach(&tab_id, true).await;
        first.input(json!({ "type": "releaseControl" })).await;
        second.input(json!({ "type": "takeControl" })).await;
        assert!(!harness.answer(&tab_id, &id, &["a.txt"]).await);
        assert!(lock(&chooser.files).is_empty());
    })
    .await;
}
