//! The browser profiles clients report, which agents may open: the catalog half of Node's
//! `ServerBrowser` (apps/server/src/preview/ServerBrowser.ts). It has one owner per process.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use indexmap::IndexMap;
use ortres_shared::atomic_write::write_file_string_atomically;
use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const DEFAULT_BROWSER_PROFILE_ID: &str = "default";
const INCOGNITO_BROWSER_PROFILE_ID: &str = "incognito";
const DEFAULT_BROWSER_RECORDING_FRAME_RATE: u32 = 30;
const BROWSER_PROFILE_ID_MAX_LENGTH: usize = 64;
const BROWSER_PROFILE_NAME_MAX_LENGTH: usize = 48;
const BROWSER_PROFILE_MAX_COUNT: usize = 24;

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
pub fn built_in_browser_profiles() -> Vec<BrowserProfile> {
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
pub struct ProfileCatalog {
    pub profiles: Vec<BrowserProfile>,
    pub default_profile_id: String,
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

struct ReportedProfiles {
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
    recording_frame_rate: u32,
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
async fn read_saved_profiles(saved_profiles_path: &Path) -> ReportedProfiles {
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

/// `PreviewReportProfilesInput` as the contract's schema decodes it. `None` is what Node refuses.
pub fn decode_report(payload: &Value) -> Option<PreviewReportProfilesInput> {
    let profiles = payload.get("profiles")?.as_array()?;
    if profiles.len() > BROWSER_PROFILE_MAX_COUNT {
        return None;
    }
    let text = |value: &Value, key: &str| value.get(key)?.as_str().map(str::to_owned);
    let profiles = profiles
        .iter()
        .map(|profile| {
            let name = js_trim(&text(profile, "name")?).to_owned();
            let length = name.encode_utf16().count();
            Some(BrowserProfile {
                id: decode_profile_id(&text(profile, "id")?).ok()?,
                name: (1..=BROWSER_PROFILE_NAME_MAX_LENGTH)
                    .contains(&length)
                    .then_some(name)?,
                kind: serde_json::from_value(profile.get("kind")?.clone()).ok()?,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let recording_frame_rate = match payload.get("recordingFrameRate") {
        None => None,
        Some(rate) => match rate.as_f64()? {
            30.0 => Some(30),
            60.0 => Some(60),
            _ => return None,
        },
    };
    Some(PreviewReportProfilesInput {
        profiles,
        default_profile_id: decode_profile_id(&text(payload, "defaultProfileId")?).ok()?,
        recording_frame_rate,
    })
}

pub struct ProfileStore {
    /// `<stateDir>/server-browser/reported-profiles.json`.
    path: PathBuf,
    state: Mutex<ReportedProfiles>,
    pub(crate) save_lock: tokio::sync::Mutex<()>,
}

fn lock(state: &Mutex<ReportedProfiles>) -> MutexGuard<'_, ReportedProfiles> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ProfileStore {
    /// Starts from the catalog saved at the last report.
    pub async fn read(path: PathBuf) -> Arc<Self> {
        let state = read_saved_profiles(&path).await;
        Arc::new(Self {
            path,
            state: Mutex::new(state),
            save_lock: tokio::sync::Mutex::new(()),
        })
    }

    pub fn reporter(self: &Arc<Self>) -> ProfileReporter {
        let mut state = lock(&self.state);
        let client = state.next_client;
        state.next_client += 1;
        ProfileReporter {
            store: Arc::clone(self),
            client,
        }
    }

    /// `None` until a client has reported, here or before a restart.
    pub fn reported(&self) -> Option<ProfileCatalog> {
        lock(&self.state).reported.clone()
    }

    pub fn recording_frame_rate(&self) -> u32 {
        lock(&self.state).recording_frame_rate
    }

    async fn save(&self) {
        let _saving = self.save_lock.lock().await;
        let contents = {
            let state = lock(&self.state);
            let Some(catalog) = &state.catalog_to_save else {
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
                Ok(contents) if contents != state.saved_profiles => contents,
                _ => return,
            }
        };
        let path = self.path.clone();
        let written = contents.clone();
        let saved =
            tokio::task::spawn_blocking(move || write_file_string_atomically(path, &written)).await;
        let cause = match saved {
            Ok(Ok(())) => return lock(&self.state).saved_profiles = contents,
            Ok(Err(error)) => error.to_string(),
            Err(error) => error.to_string(),
        };
        tracing::warn!(cause, "failed to save reported browser profiles");
    }
}

/// One client's `ProfileReporter`. Dropping it withdraws the client's report.
pub struct ProfileReporter {
    store: Arc<ProfileStore>,
    client: u64,
}

impl ProfileReporter {
    /// The report counts at once; the returned future ends when it is saved. A disconnect, even
    /// while an earlier save holds the lock, does not drop the save.
    pub fn report(&self, input: PreviewReportProfilesInput) -> BoxFuture<'static, ()> {
        {
            let mut state = lock(&self.store.state);
            if let Some(frame_rate) = input.recording_frame_rate {
                state.recording_frame_rate = frame_rate;
            }
            state.reports_by_client.shift_remove(&self.client);
            state.reports_by_client.insert(self.client, input);
            state.rebuild();
            state.catalog_to_save = state.reported.clone();
        }
        let store = Arc::clone(&self.store);
        let saving = tokio::spawn(async move { store.save().await });
        async move {
            if let Err(error) = saving.await {
                tracing::warn!(%error, "saving reported browser profiles did not finish");
            }
        }
        .boxed()
    }
}

impl Drop for ProfileReporter {
    fn drop(&mut self) {
        let mut state = lock(&self.store.state);
        state.reports_by_client.shift_remove(&self.client);
        state.rebuild();
    }
}
