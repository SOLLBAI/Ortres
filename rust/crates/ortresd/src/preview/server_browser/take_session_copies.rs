use std::cmp::Reverse;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, json};

use super::report_loaded::INCOGNITO_BROWSER_PROFILE_ID;
use super::viewer_state::{
    AGENT_TAB_IDLE_MS, AGENT_TAB_LIMIT, CLIPBOARD_WORLD, SERVER_TAB_LIMIT, blocking, size_json,
    tab_key,
};
use super::*;
use crate::preview::manager::{
    PreviewCloseInput, PreviewOpenInput, PreviewRuntime, PreviewSessionSnapshot,
};
use crate::preview::preview_browser_host::PreviewBrowserHostError;
use crate::preview::server_browser_page::{to_operation_error, without_data_payload};
use ortres_shared::atomic_write::write_file_string_atomically;
use ortres_shared::js_text::js_trim;

const DEFAULT_BROWSER_PROFILE_ID: &str = "default";
const DEFAULT_BROWSER_RECORDING_FRAME_RATE: u32 = 30;
const BROWSER_PROFILE_ID_MAX_LENGTH: usize = 64;
const BROWSER_PROFILE_NAME_MAX_LENGTH: usize = 48;

/// `BrowserProfile["kind"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserProfileKind {
    Persistent,
    Incognito,
}

/// `BrowserProfile`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserProfile {
    pub id: String,
    pub name: String,
    pub kind: BrowserProfileKind,
}

/// `PreviewReportProfilesInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewReportProfilesInput {
    pub profiles: Vec<BrowserProfile>,
    pub default_profile_id: String,
    /// `None` keeps the last reported rate, as older clients do.
    pub recording_frame_rate: Option<u32>,
}

/// `BUILT_IN_BROWSER_PROFILES`.
fn built_in_browser_profiles() -> Vec<BrowserProfile> {
    vec![
        BrowserProfile {
            id: DEFAULT_BROWSER_PROFILE_ID.to_owned(),
            name: "Default".to_owned(),
            kind: BrowserProfileKind::Persistent,
        },
        BrowserProfile {
            id: INCOGNITO_BROWSER_PROFILE_ID.to_owned(),
            name: "Incognito".to_owned(),
            kind: BrowserProfileKind::Incognito,
        },
    ]
}

fn is_built_in_browser_profile_id(id: &str) -> bool {
    id == DEFAULT_BROWSER_PROFILE_ID || id == INCOGNITO_BROWSER_PROFILE_ID
}

/// Deduplicates ids sharing a partition; only the built-in incognito id is actually ephemeral.
fn resolve_browser_profiles(user_profiles: &[BrowserProfile]) -> Vec<BrowserProfile> {
    let mut resolved = built_in_browser_profiles();
    for profile in user_profiles {
        if resolved.iter().all(|seen| seen.id != profile.id) {
            resolved.push(BrowserProfile {
                kind: BrowserProfileKind::Persistent,
                ..profile.clone()
            });
        }
    }
    resolved
}

/// The profiles agents may open, and the one they get by default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ProfileCatalog {
    profiles: Vec<BrowserProfile>,
    default_profile_id: String,
}

fn resolve_reported_profiles(profiles: &[BrowserProfile], default_id: &str) -> ProfileCatalog {
    let profiles = resolve_browser_profiles(profiles);
    let known = profiles.iter().any(|profile| profile.id == default_id);
    ProfileCatalog {
        profiles,
        default_profile_id: if known {
            default_id.to_owned()
        } else {
            DEFAULT_BROWSER_PROFILE_ID.to_owned()
        },
    }
}

pub(super) struct ReportedProfiles {
    /// The contents of `reported-profiles.json`.
    saved_profiles: String,
    /// In report order.
    reports_by_client: IndexMap<u64, PreviewReportProfilesInput>,
    next_client: u64,
    reported: Option<ProfileCatalog>,
    /// Only reports change what is saved, so the order clients disconnect in at shutdown, even while
    /// a save waits for the lock, cannot shrink the saved catalog.
    catalog_to_save: Option<ProfileCatalog>,
    /// Agent recordings encode here, so they need the client's Browser recording frame rate. The
    /// last report outlives the client, which lets agents record while no client is connected.
    pub recording_frame_rate: u32,
}

impl Default for ReportedProfiles {
    fn default() -> Self {
        Self {
            saved_profiles: String::new(),
            reports_by_client: IndexMap::new(),
            next_client: 0,
            reported: None,
            catalog_to_save: None,
            recording_frame_rate: DEFAULT_BROWSER_RECORDING_FRAME_RATE,
        }
    }
}

impl ReportedProfiles {
    /// Each client reports only the profiles in its own settings, so the catalog is their union
    /// while they stay connected. The last catalog stays usable after every client disconnects, as
    /// a single report did before.
    fn rebuild(&mut self) {
        let mut by_id: IndexMap<&str, &BrowserProfile> = IndexMap::new();
        for report in self.reports_by_client.values() {
            for profile in &report.profiles {
                by_id.insert(&profile.id, profile);
            }
        }
        let Some((_, latest)) = self.reports_by_client.last() else {
            return;
        };
        let profiles: Vec<BrowserProfile> = by_id.into_values().cloned().collect();
        self.reported = Some(resolve_reported_profiles(
            &profiles,
            &latest.default_profile_id,
        ));
    }
}

/// `SavedProfilesJson`. Each client's report is capped, but the saved catalog is their union, so it
/// has no cap.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedProfiles {
    profiles: Vec<BrowserProfile>,
    default_profile_id: String,
}

fn decode_profile_id(id: &str) -> Result<String, String> {
    let id = js_trim(id);
    // Control characters could collide with client cache-key delimiters and select another partition.
    if id.is_empty()
        || id.encode_utf16().count() > BROWSER_PROFILE_ID_MAX_LENGTH
        || id.chars().any(char::is_control)
    {
        return Err("invalid browser profile id".to_owned());
    }
    Ok(id.to_owned())
}

fn decode_saved_profiles(contents: &str) -> Result<SavedProfiles, String> {
    let saved: SavedProfiles = serde_json::from_str(contents).map_err(|error| error.to_string())?;
    let mut profiles = Vec::with_capacity(saved.profiles.len());
    for profile in saved.profiles {
        let name = js_trim(&profile.name);
        if name.is_empty() || name.encode_utf16().count() > BROWSER_PROFILE_NAME_MAX_LENGTH {
            return Err("invalid browser profile name".to_owned());
        }
        profiles.push(BrowserProfile {
            id: decode_profile_id(&profile.id)?,
            name: name.to_owned(),
            kind: profile.kind,
        });
    }
    Ok(SavedProfiles {
        profiles,
        default_profile_id: decode_profile_id(&saved.default_profile_id)?,
    })
}

/// Clients report profiles only when they connect, so the catalog at the last report is kept on disk
/// for agents and scheduled tasks that open a profile after a restart.
pub(super) async fn read_saved_profiles(saved_profiles_path: &Path) -> ReportedProfiles {
    let file = saved_profiles_path.to_owned();
    let read = tokio::task::spawn_blocking(move || std::fs::read(file)).await;
    let saved_profiles = match read {
        Ok(Ok(contents)) => String::from_utf8_lossy(&contents).into_owned(),
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        failure => {
            let cause = match failure {
                Ok(Err(error)) => error.to_string(),
                _ => "the read did not finish".to_owned(),
            };
            tracing::warn!(
                path = %saved_profiles_path.display(),
                cause,
                "failed to read saved browser profiles"
            );
            String::new()
        }
    };
    let reported = match decode_saved_profiles(&saved_profiles) {
        Ok(saved) => Some(resolve_reported_profiles(
            &saved.profiles,
            &saved.default_profile_id,
        )),
        Err(cause) => {
            if !saved_profiles.is_empty() {
                tracing::warn!(
                    path = %saved_profiles_path.display(),
                    cause,
                    "ignoring invalid saved browser profiles"
                );
            }
            None
        }
    };
    ReportedProfiles {
        saved_profiles,
        catalog_to_save: reported.clone(),
        reported,
        ..ReportedProfiles::default()
    }
}

/// One client's `ProfileReporter`. Dropping it withdraws the client's report.
pub struct ProfileReporter {
    inner: Arc<Inner>,
    client: u64,
}

impl ProfileReporter {
    /// The report counts at once; the returned future ends when it is saved. A disconnect, even
    /// while an earlier save holds the lock, does not drop the save.
    pub fn report(&self, input: PreviewReportProfilesInput) -> BoxFuture<'static, ()> {
        {
            let profiles = &mut lock(&self.inner.state).profiles;
            if let Some(frame_rate) = input.recording_frame_rate {
                profiles.recording_frame_rate = frame_rate;
            }
            profiles.reports_by_client.shift_remove(&self.client);
            profiles.reports_by_client.insert(self.client, input);
            profiles.rebuild();
            profiles.catalog_to_save = profiles.reported.clone();
        }
        let inner = Arc::clone(&self.inner);
        self.inner
            .promise(async move { inner.save_reported_profiles().await }, ())
            .boxed()
    }
}

impl Drop for ProfileReporter {
    fn drop(&mut self) {
        let profiles = &mut lock(&self.inner.state).profiles;
        profiles.reports_by_client.shift_remove(&self.client);
        profiles.rebuild();
    }
}

impl ServerBrowser {
    pub fn profile_reporter(&self) -> ProfileReporter {
        let profiles = &mut lock(&self.inner.state).profiles;
        let client = profiles.next_client;
        profiles.next_client += 1;
        ProfileReporter {
            inner: Arc::clone(&self.inner),
            client,
        }
    }
}

/// Releases an `openTab` reservation.
struct Reservation {
    inner: Arc<Inner>,
    key: Arc<Mutex<String>>,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let key = lock(&self.key).clone();
        lock(&self.inner.state).pending_tabs.shift_remove(&key);
    }
}

impl State {
    fn opening_reservations(&self) -> impl Iterator<Item = &PendingTab> {
        self.pending_tabs
            .iter()
            .filter(|(key, _)| !self.tabs.contains_key(*key))
            .map(|(_, pending)| pending)
    }

    fn server_at_tab_limit(&self) -> bool {
        self.tabs.len() + self.opening_reservations().count() >= SERVER_TAB_LIMIT
    }

    fn agent_at_tab_limit(&self, agent_session_id: &str) -> bool {
        let owned = |agent_id: &Option<String>| agent_id.as_deref() == Some(agent_session_id);
        self.tabs
            .values()
            .filter(|tab| owned(&tab.agent_id))
            .count()
            + self
                .opening_reservations()
                .filter(|pending| owned(&pending.agent_id))
                .count()
            >= AGENT_TAB_LIMIT
    }
}

impl Inner {
    async fn take_session_copies(
        cdp: &dyn BrowserCdpSession,
        since: i64,
        until: i64,
    ) -> Vec<String> {
        let Ok(tree) = cdp.send("Page.getFrameTree", json!({})).await else {
            return Vec::new();
        };
        let mut frame_ids = Vec::new();
        if let Some(root) = tree.get("frameTree") {
            collect_frame_ids(root, &mut frame_ids);
        }
        futures::future::join_all(frame_ids.into_iter().map(|frame_id| async move {
            let read = async {
                let world = cdp
                    .send(
                        "Page.createIsolatedWorld",
                        json!({ "frameId": frame_id, "worldName": CLIPBOARD_WORLD }),
                    )
                    .await?;
                cdp.send(
                    "Runtime.evaluate",
                    json!({
                        "contextId": world.get("executionContextId"),
                        "expression": format!("globalThis.takeCopy?.({since}, {until})"),
                        "returnByValue": true,
                    }),
                )
                .await
            };
            read.await
                .ok()
                .and_then(|answer| Some(answer.pointer("/result/value")?.as_str()?.to_owned()))
                .unwrap_or_default()
        }))
        .await
    }

    pub(super) async fn take_copied_text(
        tab: &ServerTab,
        since: i64,
        until: i64,
    ) -> Option<String> {
        let mut sessions = vec![Arc::clone(&tab.cdp)];
        sessions.extend(tab.state().frame_sessions.values().cloned());
        futures::future::join_all(
            sessions
                .iter()
                .map(|cdp| Self::take_session_copies(cdp.as_ref(), since, until)),
        )
        .await
        .into_iter()
        .flatten()
        .find(|text| !text.is_empty())
    }

    pub(super) async fn adopt_popup(
        self: &Arc<Self>,
        opener: &Arc<ServerTab>,
        popup: Arc<dyn BrowserPage>,
    ) {
        let color_scheme = {
            let state = opener.state();
            (!state.closing).then_some(state.color_scheme)
        };
        let Some(color_scheme) = color_scheme else {
            let _ = popup.close(false).await;
            return;
        };
        let url = popup.url();
        let scheme = url.to_ascii_lowercase();
        let is_web = scheme.starts_with("http:") || scheme.starts_with("https:");
        let controller = opener.controlling_viewer();
        let inner = Arc::clone(self);
        let adopted = Arc::clone(&popup);
        let opener_tab_id = opener.tab_id.clone();
        let opened = self
            .open_tab(
                PreviewOpenInput {
                    thread_id: opener.thread_id.clone(),
                    url: is_web.then_some(url),
                    viewport: None,
                    profile_id: opener.profile_id.clone(),
                    runtime: Some(PreviewRuntime::Server),
                    color_scheme: Some(color_scheme),
                    zoom_factor: None,
                    reveal: opener.agent_id.is_some().then_some(false),
                    automation_owner: opener.agent_id.clone(),
                    before_publish: Some(Box::new(move |snapshot| {
                        lock(&inner.state).adopted_pages.insert(
                            tab_key(&snapshot.thread_id, &snapshot.tab_id),
                            AdoptedPage {
                                page: Arc::clone(&adopted),
                                opener_tab_id: opener_tab_id.clone(),
                            },
                        );
                    })),
                },
                false,
            )
            .await;
        match opened {
            Ok(tab) => {
                if opener.agent_id.is_none()
                    && let Some(controller) = controller
                {
                    controller.push(ServerBrowserViewerOutput::Popup {
                        tab_id: tab.tab_id.clone(),
                    });
                }
            }
            Err(_) => {
                let _ = popup.close(false).await;
            }
        }
    }

    pub(super) fn ensure_tab(
        self: &Arc<Self>,
        snapshot: PreviewSessionSnapshot,
    ) -> Promise<Result<Arc<ServerTab>, SharedError>> {
        let key = tab_key(&snapshot.thread_id, &snapshot.tab_id);
        let mut state = lock(&self.state);
        if let Some(promise) = state
            .pending_tabs
            .get(&key)
            .and_then(|pending| pending.promise.clone())
        {
            return promise;
        }
        if let Some(existing) = state.tabs.get(&key).cloned() {
            return async move { Ok(existing) }.boxed().shared();
        }
        let agent_id = snapshot.automation_owner.clone();
        let inner = Arc::clone(self);
        let pending_key = key.clone();
        let opening = self.promise(
            async move {
                let opened = inner.create_tab(snapshot, None).await;
                if let Err(cause) = &opened {
                    match cause.downcast_ref::<PreviewBrowserHostError>() {
                        Some(setup) => tracing::warn!("{}", setup.message()),
                        None => {
                            tracing::warn!(cause = %cause, "server preview tab failed to start");
                        }
                    }
                }
                let mut state = lock(&inner.state);
                state.pending_tabs.shift_remove(&pending_key);
                state.closed_pending_tabs.remove(&pending_key);
                opened
            },
            Err(js_error("The preview tab closed.")),
        );
        state.pending_tabs.insert(
            key,
            PendingTab {
                agent_id,
                promise: Some(opening.clone()),
            },
        );
        opening
    }

    pub(super) async fn find_tab(
        self: &Arc<Self>,
        thread_id: &str,
        tab_id: &str,
    ) -> Result<Arc<ServerTab>, ServerBrowserError> {
        if let Some(existing) = self.tab(thread_id, tab_id) {
            return Ok(existing);
        }
        let Some(snapshot) = self.server_session(thread_id, tab_id) else {
            return Err(ServerBrowserError::TabNotFound(
                ServerBrowserTabNotFoundError {
                    thread_id: thread_id.to_owned(),
                    tab_id: tab_id.to_owned(),
                },
            ));
        };
        self.ensure_tab(snapshot).await.map_err(|cause| {
            match cause.downcast_ref::<ServerBrowserTabNotFoundError>() {
                Some(error) => ServerBrowserError::TabNotFound(error.clone()),
                None => ServerBrowserError::Launch(ServerBrowserLaunchError { cause }),
            }
        })
    }

    /// The desktop draws its tabs in its own webview, so they never get a streamed viewer.
    pub(super) fn is_visible(&self, tab: &ServerTab) -> bool {
        !tab.state().viewers.is_empty()
            || (tab.desktop.is_some() && self.desktop_channel.is_shown(&tab.desktop_key()))
    }

    fn idle_agent_tabs(&self) -> Vec<Arc<ServerTab>> {
        let cutoff = self.clock.now_ms() - AGENT_TAB_IDLE_MS;
        let reclaiming = lock(&self.state).reclaiming_tabs.clone();
        self.tabs()
            .into_iter()
            .filter(|tab| {
                tab.agent_id.is_some()
                    && !reclaiming.contains(&tab.key())
                    && !self.is_visible(tab)
                    && tab.state().used_at < cutoff
            })
            .collect()
    }

    /// The desktop app renders every server tab, so idle desktop agent tabs would otherwise hold the
    /// server's budget forever. Hidden ones give up their slots, longest idle first, only when an
    /// agent needs one and has room for it.
    async fn free_idle_agent_slot(self: &Arc<Self>) {
        let Some(longest_idle) = self
            .idle_agent_tabs()
            .into_iter()
            .min_by_key(|tab| tab.state().used_at)
        else {
            return;
        };
        let key = longest_idle.key();
        if !lock(&self.state).reclaiming_tabs.insert(key.clone()) {
            return;
        }
        self.manager
            .close(PreviewCloseInput {
                thread_id: longest_idle.thread_id.clone(),
                tab_id: Some(longest_idle.tab_id.clone()),
            })
            .await;
        self.drop_tab(&longest_idle, false, false);
        lock(&self.state).reclaiming_tabs.remove(&key);
    }

    async fn reserve_slot(
        self: &Arc<Self>,
        automation_owner: Option<&str>,
        reclaim_idle_slot: bool,
    ) -> Result<Reservation, SharedError> {
        loop {
            {
                let mut state = lock(&self.state);
                let server_full = state.server_at_tab_limit();
                let blocked = automation_owner
                    .is_some_and(|agent| server_full || state.agent_at_tab_limit(agent));
                if !blocked {
                    let key = uuid::Uuid::new_v4().to_string();
                    state.pending_tabs.insert(
                        key.clone(),
                        PendingTab {
                            agent_id: automation_owner.map(str::to_owned),
                            promise: None,
                        },
                    );
                    return Ok(Reservation {
                        inner: Arc::clone(self),
                        key: Arc::new(Mutex::new(key)),
                    });
                }
                let agent_full =
                    automation_owner.is_some_and(|agent| state.agent_at_tab_limit(agent));
                if !reclaim_idle_slot || agent_full {
                    return Err(tab_limit_error());
                }
            }
            if self.idle_agent_tabs().is_empty() {
                return Err(tab_limit_error());
            }
            self.free_idle_agent_slot().await;
        }
    }

    /// A Playwright launch must settle before its capacity can be released, so the work runs to its
    /// end even when the caller goes away.
    pub(super) fn open_tab(
        self: &Arc<Self>,
        mut input: PreviewOpenInput,
        reclaim_idle_slot: bool,
    ) -> Promise<Result<Arc<ServerTab>, SharedError>> {
        let inner = Arc::clone(self);
        self.promise(
            async move {
                let reservation = inner
                    .reserve_slot(input.automation_owner.as_deref(), reclaim_idle_slot)
                    .await
                    .map_err(operation_failure)?;
                let agent_id = input.automation_owner.clone();
                let key = Arc::clone(&reservation.key);
                let before_publish = input.before_publish.take();
                let reserving = Arc::downgrade(&inner);
                input.before_publish = Some(Box::new(move |snapshot| {
                    if let Some(inner) = reserving.upgrade() {
                        let mut key = lock(&key);
                        let mut state = lock(&inner.state);
                        state.pending_tabs.shift_remove(&*key);
                        *key = tab_key(&snapshot.thread_id, &snapshot.tab_id);
                        state.pending_tabs.insert(
                            key.clone(),
                            PendingTab {
                                agent_id: agent_id.clone(),
                                promise: None,
                            },
                        );
                    }
                    if let Some(before_publish) = &before_publish {
                        before_publish(snapshot);
                    }
                }));
                let snapshot = inner
                    .manager
                    .open(input)
                    .map_err(|error| -> SharedError { Arc::new(error) })?;
                let close = PreviewCloseInput {
                    thread_id: snapshot.thread_id.clone(),
                    tab_id: Some(snapshot.tab_id.clone()),
                };
                match inner.ensure_tab(snapshot).await {
                    Ok(tab) => Ok(tab),
                    Err(cause) => {
                        inner.manager.close(close).await;
                        Err(operation_failure(cause))
                    }
                }
            },
            Err(js_error("The preview tab closed.")),
        )
    }

    /// Desktop browsing bypasses streamed viewers and server input tracking, so these idle signals
    /// only apply to headless tabs.
    pub(super) fn close_idle_agent_tabs(self: &Arc<Self>) {
        for tab in self.idle_agent_tabs() {
            if tab.desktop.is_none() {
                self.drop_tab(&tab, true, false);
            }
        }
    }

    pub(super) fn latest_thread_tab(
        &self,
        thread_id: &str,
        agent_session_id: Option<&str>,
    ) -> Option<Arc<ServerTab>> {
        let thread_tabs: Vec<Arc<ServerTab>> = self
            .tabs()
            .into_iter()
            .filter(|tab| tab.thread_id == thread_id)
            .collect();
        thread_tabs
            .iter()
            .filter(|tab| owned_by(tab, agent_session_id))
            .min_by_key(|tab| Reverse(tab.created_at))
            .or_else(|| {
                thread_tabs
                    .iter()
                    .min_by_key(|tab| (Reverse(self.is_visible(tab)), Reverse(tab.state().used_at)))
            })
            .cloned()
    }

    async fn save_reported_profiles(&self) {
        let _saving = self.save_profiles_lock.lock().await;
        let contents = {
            let state = lock(&self.state);
            let Some(catalog) = &state.profiles.catalog_to_save else {
                return;
            };
            let saved = SavedProfiles {
                profiles: catalog
                    .profiles
                    .iter()
                    .filter(|profile| !is_built_in_browser_profile_id(&profile.id))
                    .cloned()
                    .collect(),
                default_profile_id: catalog.default_profile_id.clone(),
            };
            match serde_json::to_string(&saved) {
                Ok(contents) if contents != state.profiles.saved_profiles => contents,
                _ => return,
            }
        };
        let path = self.saved_profiles_path.clone();
        let written = contents.clone();
        match blocking(move || write_file_string_atomically(path, &written)).await {
            Ok(()) => lock(&self.state).profiles.saved_profiles = contents,
            Err(cause) => {
                tracing::warn!(cause = %cause, "failed to save reported browser profiles");
            }
        }
    }

    fn profile_status(&self) -> Map<String, Value> {
        let reported = lock(&self.state).profiles.reported.clone();
        let profiles = reported
            .as_ref()
            .map_or_else(built_in_browser_profiles, |reported| {
                reported.profiles.clone()
            });
        let mut status = Map::new();
        status.insert(
            "profiles".to_owned(),
            profiles
                .iter()
                .map(|profile| {
                    let mut entry = json!({ "id": profile.id, "name": profile.name });
                    if profile.kind == BrowserProfileKind::Incognito {
                        entry["incognito"] = json!(true);
                    }
                    entry
                })
                .collect(),
        );
        if let Some(reported) = reported {
            status.insert(
                "defaultProfileId".to_owned(),
                json!(reported.default_profile_id),
            );
        }
        status
    }

    pub(super) fn resolve_open_profile(
        &self,
        requested: Option<&str>,
    ) -> Result<Option<String>, SharedError> {
        let reported = lock(&self.state).profiles.reported.clone();
        let Some(requested) = requested else {
            return Ok(reported.map(|reported| reported.default_profile_id));
        };
        let profiles =
            reported.map_or_else(built_in_browser_profiles, |reported| reported.profiles);
        let wanted = requested.to_lowercase();
        let found = profiles
            .iter()
            .find(|profile| profile.id == requested)
            .or_else(|| {
                profiles
                    .iter()
                    .find(|profile| profile.name.to_lowercase() == wanted)
            });
        if let Some(found) = found {
            return Ok(Some(found.id.clone()));
        }
        let known: Vec<String> = profiles
            .iter()
            .map(|profile| format!("{} (id {})", profile.name, profile.id))
            .collect();
        Err(operation_error(
            "PreviewAutomationUnknownProfileError",
            format!(
                "No browser profile is named \"{requested}\". Use one of: {}.",
                known.join(", ")
            ),
        ))
    }

    pub(super) fn load_error_of(&self, tab: &ServerTab) -> Option<PreviewAutomationLoadError> {
        let (load_error, generation) = {
            let state = tab.state();
            if state.crash.is_some() {
                return state.crash.clone();
            }
            (state.load_error.clone(), state.navigation_generation)
        };
        if !tab.page.url().starts_with("chrome-error://") {
            return None;
        }
        // A desktop failure from before CDP attached is superseded by any navigation we observe.
        if load_error.is_some() || tab.desktop.is_none() || generation > 0 {
            return load_error;
        }
        let reported = self.desktop_channel.load_failure(&tab.desktop_key())?;
        Some(PreviewAutomationLoadError {
            url: without_data_payload(&reported.url),
            ..reported
        })
    }

    pub(super) fn assert_navigation_succeeded(&self, tab: &ServerTab) -> Result<(), SharedError> {
        let Some(failure) = self.load_error_of(tab) else {
            return Ok(());
        };
        let url = match reqwest::Url::parse(&failure.url) {
            Ok(mut diagnostic_url) => {
                // Both fail only on a URL that cannot hold credentials.
                let _ = diagnostic_url.set_username("");
                let _ = diagnostic_url.set_password(None);
                diagnostic_url.set_query(None);
                diagnostic_url.set_fragment(None);
                without_data_payload(diagnostic_url.as_str())
            }
            Err(_) => "the requested page".to_owned(),
        };
        Err(Arc::new(ServerBrowserOperationError {
            tag: "PreviewAutomationExecutionError".to_owned(),
            message: format!("Navigation to {url} failed: {}", failure.description),
            detail: Some(json!({
                "url": url,
                "code": failure.code,
                "description": failure.description,
            })),
            cause: None,
        }))
    }

    pub(super) async fn status_with_title(
        self: &Arc<Self>,
        tab: Option<&Arc<ServerTab>>,
        agent_session_id: Option<&str>,
    ) -> Value {
        let Some(tab) = tab else {
            let mut status = Map::from_iter([
                ("available".to_owned(), json!(false)),
                ("visible".to_owned(), json!(false)),
                ("tabId".to_owned(), Value::Null),
                ("url".to_owned(), Value::Null),
                ("title".to_owned(), Value::Null),
                ("loading".to_owned(), json!(false)),
            ]);
            status.extend(self.profile_status());
            return Value::Object(status);
        };
        let load_error = self.load_error_of(tab);
        let url = tab_url(tab, load_error.as_ref());
        let (viewport, title) = futures::join!(
            self.status_viewport(tab),
            self.status_title(tab, url.is_some())
        );
        let mut status = Map::from_iter([
            ("available".to_owned(), json!(true)),
            ("visible".to_owned(), json!(self.is_visible(tab))),
            ("tabId".to_owned(), json!(tab.tab_id)),
            ("url".to_owned(), json!(url)),
            ("title".to_owned(), json!(title)),
        ]);
        if let Some(load_error) = load_error {
            status.insert("loadError".to_owned(), json!(load_error));
        }
        status.insert(
            "control".to_owned(),
            json!({
                "owner": tab_owner(tab),
                "ownedByCaller": owned_by(tab, agent_session_id),
                "generation": tab.control.generation(),
            }),
        );
        status.insert(
            "dialog".to_owned(),
            Self::dialog_status(tab).map_or(Value::Null, |dialog| {
                json!({
                    "type": dialog.kind,
                    "message": dialog.message,
                    "defaultValue": dialog.default_value,
                })
            }),
        );
        {
            let state = tab.state();
            status.insert("loading".to_owned(), json!(state.loading));
            status.insert(
                "fileChooser".to_owned(),
                state.file_chooser.as_ref().map_or(
                    Value::Null,
                    |open| json!({ "multiple": open.chooser.is_multiple(), "accept": open.accept }),
                ),
            );
            status.insert("viewportSetting".to_owned(), json!(state.setting));
            status.insert(
                "downloads".to_owned(),
                state
                    .downloads
                    .iter()
                    .map(|download| {
                        json!({
                            "fileName": download.file_name,
                            "path": download.path,
                            "sizeBytes": download.size_bytes,
                            "url": download.url,
                            "completedAt": download.completed_at,
                        })
                    })
                    .collect(),
            );
        }
        if let Some(viewport) = viewport {
            status.insert("viewport".to_owned(), size_json(viewport));
        }
        status.insert(
            "tabs".to_owned(),
            self.tabs()
                .iter()
                .filter(|candidate| candidate.thread_id == tab.thread_id)
                .map(|candidate| self.tab_summary(candidate, agent_session_id))
                .collect(),
        );
        status.extend(self.profile_status());
        Value::Object(status)
    }

    fn tab_summary(&self, tab: &Arc<ServerTab>, agent_session_id: Option<&str>) -> Value {
        let url = if tab.page.url() == "about:blank" {
            None
        } else {
            tab_url(tab, self.load_error_of(tab).as_ref())
        };
        let mut summary = json!({
            "tabId": tab.tab_id,
            "url": url,
            "owner": tab_owner(tab),
            "ownedByCaller": owned_by(tab, agent_session_id),
            "visible": self.is_visible(tab),
        });
        if let Some(opener_tab_id) = &tab.opener_tab_id {
            summary["openerTabId"] = json!(opener_tab_id);
        }
        if let Some(profile_id) = &tab.profile_id {
            summary["profileId"] = json!(profile_id);
        }
        summary
    }

    async fn status_viewport(self: &Arc<Self>, tab: &Arc<ServerTab>) -> Option<Size> {
        if tab.desktop.is_none() {
            return tab.viewport_size();
        }
        let inner = Arc::clone(self);
        let measured = Arc::clone(tab);
        // A late measurement still lands in `desktop_viewport` for the next status.
        let read = self.promise(
            async move { inner.desktop_status_viewport(&measured).await },
            None,
        );
        match self.within(read, STATUS_READ_MS).await {
            Some(viewport) => viewport,
            None => tab.state().desktop_viewport,
        }
    }

    async fn status_title(&self, tab: &ServerTab, has_url: bool) -> Option<String> {
        if !has_url || tab.state().dialog.is_some() {
            return None;
        }
        self.within(tab.page.title(), STATUS_READ_MS)
            .await?
            .ok()
            .filter(|title| !title.is_empty())
    }
}

/// `control.agentId === agentSessionId`, where a missing session owns nothing.
fn owned_by(tab: &ServerTab, agent_session_id: Option<&str>) -> bool {
    agent_session_id.is_some() && tab.agent_id.as_deref() == agent_session_id
}

fn tab_owner(tab: &ServerTab) -> &'static str {
    if tab.control.controller().is_some() {
        "human"
    } else if tab.agent_id.is_some() {
        "agent"
    } else {
        "unclaimed"
    }
}

fn tab_url(tab: &ServerTab, load_error: Option<&PreviewAutomationLoadError>) -> Option<String> {
    if let Some(load_error) = load_error {
        return Some(load_error.url.clone());
    }
    let url = without_data_payload(&tab.page.url());
    (url != "about:blank").then_some(url)
}

fn collect_frame_ids(node: &Value, frame_ids: &mut Vec<String>) {
    if let Some(id) = node.pointer("/frame/id").and_then(Value::as_str) {
        frame_ids.push(id.to_owned());
    }
    for child in node
        .get("childFrames")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        collect_frame_ids(child, frame_ids);
    }
}

fn tab_limit_error() -> SharedError {
    control_interrupted(
        &format!(
            "Too many server browser tabs are open ({AGENT_TAB_LIMIT} per agent session, {SERVER_TAB_LIMIT} per server). Close one with t3_preview_close or reuse one from preview_status tabs."
        ),
        "tabLimit",
    )
}

/// `ServerBrowserPage.toOperationError`.
fn operation_failure(cause: SharedError) -> SharedError {
    Arc::new(to_operation_error(cause.as_ref(), None))
}
