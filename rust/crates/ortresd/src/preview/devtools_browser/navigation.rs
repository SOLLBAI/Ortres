//! `goto`, `reload`, `goBack` and `goForward`.

use serde_json::json;
use tokio::sync::broadcast::Receiver;
use tokio::sync::broadcast::error::RecvError;

use super::connection::until_true;
use super::frames::{FrameData, Navigation};
use super::page::Page;
use super::progress::Progress;
use super::{CLOSED, js_error, lock};
use crate::preview::server_browser_page::Error;

fn reached(frame: &FrameData, state: &str) -> bool {
    match state {
        "load" => frame.loaded,
        "domcontentloaded" => frame.content_loaded,
        // "commit", which every wait starts after.
        _ => true,
    }
}

impl Page {
    fn navigations(&self) -> Receiver<Navigation> {
        lock(&self.state).navigations.subscribe()
    }

    /// The main frame's next navigation that `wanted` accepts.
    async fn next_navigation(
        &self,
        navigations: &mut Receiver<Navigation>,
        wanted: impl Fn(&Navigation) -> bool,
    ) -> Result<Navigation, Error> {
        let main = self.main_frame_handle().id;
        let closed = until_true(self.closed_flag());
        tokio::pin!(closed);
        loop {
            let navigation = tokio::select! {
                biased;
                navigation = navigations.recv() => navigation,
                () = &mut closed => return Err(js_error(CLOSED)),
            };
            match navigation {
                Ok(navigation) if navigation.frame == main && wanted(&navigation) => {
                    return Ok(navigation);
                }
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return Err(js_error(CLOSED)),
            }
        }
    }

    pub(super) async fn wait_for_lifecycle(&self, name: &'static str) -> Result<(), Error> {
        if self.open_dialog().is_some() {
            return Ok(());
        }
        let mut dialogs = self.dialogs();
        let reached = self.until(|state| {
            let main = state.main_frame()?;
            reached(main, name).then_some(Ok(()))
        });
        tokio::select! {
            biased;
            result = reached => result,
            _ = dialogs.changed() => Ok(()),
        }
    }

    pub(super) async fn navigate(
        &self,
        progress: &Progress,
        url: &str,
        wait_until: &'static str,
    ) -> Result<(), Error> {
        let mut dialogs = self.dialogs();
        let navigating = self.navigate_loaded(progress, url, wait_until);
        // A dialog blocks the load event; the navigation result reports the dialog instead.
        tokio::select! {
            biased;
            result = navigating => result,
            _ = dialogs.changed() => Ok(()),
        }
    }

    async fn navigate_loaded(
        &self,
        progress: &Progress,
        url: &str,
        wait_until: &'static str,
    ) -> Result<(), Error> {
        progress.log(format!(
            "navigating to \"{url}\", waiting until \"{wait_until}\""
        ));
        let url = if url.starts_with("localhost") || url.starts_with("127.0.0.1") {
            format!("http://{url}")
        } else {
            url.to_owned()
        };
        let mut navigations = self.navigations();
        let params = json!({
            "url": url,
            "frameId": self.target_id,
            "referrerPolicy": "unsafeUrl",
        });
        let answer = self.session.call("Page.navigate", params).await?;
        if answer["isDownload"] == true {
            return Err(js_error("Download is starting"));
        }
        if let Some(text) = answer["errorText"].as_str().filter(|text| !text.is_empty()) {
            return Err(js_error(format!("{text} at {url}")));
        }
        let loader = answer["loaderId"].as_str().filter(|id| !id.is_empty());
        let Some(loader) = loader else {
            let same_document = |navigation: &Navigation| navigation.new_document.is_none();
            self.next_navigation(&mut navigations, same_document)
                .await?;
            return self.wait_for_lifecycle(wait_until).await;
        };
        let is_this = |navigation: &Navigation| {
            let document = navigation.new_document.as_ref();
            document.is_some_and(|document| document.id.as_deref() == Some(loader))
        };
        let navigation = self
            .next_navigation(&mut navigations, |navigation| {
                is_this(navigation)
                    || (navigation.new_document.is_some() && navigation.error.is_none())
            })
            .await?;
        if !is_this(&navigation) {
            return Err(js_error(format!(
                "Navigation to \"{url}\" is interrupted by another navigation to \"{}\"",
                navigation.url
            )));
        }
        if let Some(error) = navigation.error {
            return Err(js_error(error));
        }
        self.wait_for_lifecycle(wait_until).await
    }

    async fn wait_for_navigation(
        &self,
        progress: &Progress,
        mut navigations: Receiver<Navigation>,
        needs_new_document: bool,
        wait_until: &'static str,
    ) -> Result<(), Error> {
        progress.log(format!("waiting for navigation until \"{wait_until}\""));
        let navigation = self
            .next_navigation(&mut navigations, |navigation| {
                navigation.error.is_some()
                    || !needs_new_document
                    || navigation.new_document.is_some()
            })
            .await?;
        if let Some(error) = navigation.error {
            return Err(js_error(error));
        }
        progress.log(format!("  navigated to \"{}\"", navigation.url));
        self.wait_for_lifecycle(wait_until).await
    }

    pub(super) async fn load_again(
        &self,
        progress: &Progress,
        wait_until: &'static str,
    ) -> Result<(), Error> {
        let navigations = self.navigations();
        self.session.call("Page.reload", json!({})).await?;
        self.wait_for_navigation(progress, navigations, true, wait_until)
            .await
    }

    /// Goes `delta` entries through the history; without one to go to it stays.
    pub(super) async fn go(
        &self,
        progress: &Progress,
        delta: i64,
        wait_until: &'static str,
    ) -> Result<(), Error> {
        let navigations = self.navigations();
        let history = self
            .session
            .call("Page.getNavigationHistory", json!({}))
            .await?;
        let at = history["currentIndex"].as_i64().unwrap_or_default() + delta;
        let entry = usize::try_from(at)
            .ok()
            .and_then(|at| history["entries"].get(at));
        let Some(entry) = entry else {
            return Ok(());
        };
        let params = json!({ "entryId": entry["id"] });
        self.session
            .call("Page.navigateToHistoryEntry", params)
            .await?;
        self.wait_for_navigation(progress, navigations, false, wait_until)
            .await
    }
}
