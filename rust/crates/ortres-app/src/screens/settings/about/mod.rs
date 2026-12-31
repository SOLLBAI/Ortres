//! Settings → About and open-source licences (S3, #4167), following the web panels
//! `_chat.settings.about.tsx` (rendering `AboutSettingsPanel`), `AboutVersionTitle.tsx` and
//! `OpenSourceLicenses.tsx`.
//!
//! State comes from `fixture.json` in this folder; no secret, real name or real path is recorded
//! there. The page is built from the shared controls in `crate::ui`.
//! Every interaction goes through one `AboutAction` callback (the F4 server calls). The licence
//! manifest loads on each visit and retries on demand, so a failed load never stays stuck.

pub mod strings;
mod view;

use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Value, json};

use crate::theme::Theme;

pub use strings as copy;
pub use view::AboutScreen;

type OnAction = Arc<dyn Fn(AboutAction) + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub enum AboutAction {
    CopyVersion(String),
    OpenLink(String),
    CheckForUpdates,
    DownloadUpdate,
    InstallUpdate,
    RetryLicenses,
    SetSearchOpen(bool),
    SetQuery(String),
    ToggleLicense(String),
    ShowLicenses,
    ShowAbout,
    Uninstall,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AccessState {
    Ready,
    Disconnected,
    Checking,
    Denied(String),
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct OrganizationPolicy {
    pub organization: String,
    pub support_url: Option<String>,
}

/// What the desktop says it would remove.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct UninstallPlan {
    pub paths: Vec<String>,
    pub cli_command_path: Option<String>,
    pub has_background_service: bool,
    pub is_packaged: bool,
}

/// The word that has to be typed before the app is removed.
pub const UNINSTALL_PHRASE: &str = "UNINSTALL";

#[derive(Clone, Debug, PartialEq, Default)]
pub struct UpdateState {
    pub status: String,
    pub available_version: Option<String>,
    pub downloaded_version: Option<String>,
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LicenseEntry {
    pub kind: String,
    pub name: String,
    pub version: Option<String>,
    pub license: String,
    pub bundles: Vec<String>,
    pub source_url: Option<String>,
    pub notice_text: String,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub enum LicensesState {
    #[default]
    Loading,
    Loaded(Vec<LicenseEntry>),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct AboutModel {
    pub access: AccessState,
    pub version: String,
    pub organization: Option<OrganizationPolicy>,
    pub welcome_available: bool,
    pub privacy_url: String,
    pub update: UpdateState,
    pub licenses: LicensesState,
    pub query: String,
    pub search_open: bool,
    pub open_entry: Option<String>,
    pub licences_view: bool,
    /// Only the desktop app can remove itself.
    pub uninstall_plan: Option<UninstallPlan>,
    pub uninstall_open: bool,
    pub uninstall_text: String,
    pub uninstall_running: bool,
}

impl AboutModel {
    pub fn recorded() -> Self {
        Self::from_fixture(
            &serde_json::from_str(include_str!("fixture.json")).unwrap_or_else(|_| json!({})),
        )
    }

    pub fn from_fixture(value: &Value) -> Self {
        let access = match value.get("access").and_then(Value::as_str) {
            Some("disconnected") => AccessState::Disconnected,
            Some("checking") => AccessState::Checking,
            Some("denied") => AccessState::Denied(
                value
                    .get("accessError")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            ),
            _ => AccessState::Ready,
        };
        let update = value.get("update").cloned().unwrap_or_else(|| json!({}));
        let licenses = match value.get("licenses").and_then(Value::as_object) {
            Some(licenses) => match licenses.get("state").and_then(Value::as_str) {
                Some("loading") => LicensesState::Loading,
                Some("failed") => LicensesState::Failed(
                    licenses
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or(copy::MANIFEST_COULD_NOT_LOAD)
                        .to_owned(),
                ),
                _ => match decode_manifest(&json!({
                    "schemaVersion": 1,
                    "entries": licenses.get("entries").cloned().unwrap_or_else(|| json!([])),
                })) {
                    Ok(entries) => LicensesState::Loaded(entries),
                    Err(message) => LicensesState::Failed(message),
                },
            },
            None => LicensesState::Loading,
        };
        Self {
            access,
            version: value
                .get("version")
                .and_then(Value::as_str)
                .unwrap_or("0.0.0")
                .to_owned(),
            organization: value
                .get("organization")
                .filter(|organization| organization.is_object())
                .map(|organization| OrganizationPolicy {
                    organization: organization
                        .get("organization")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    support_url: organization
                        .get("supportUrl")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                }),
            welcome_available: value
                .get("welcomeAvailable")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            privacy_url: value
                .get("privacyUrl")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            update: UpdateState {
                status: update
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("up-to-date")
                    .to_owned(),
                available_version: update
                    .get("availableVersion")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                downloaded_version: update
                    .get("downloadedVersion")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                enabled: update
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
            },
            licenses,
            query: String::new(),
            search_open: false,
            open_entry: None,
            licences_view: false,
            uninstall_plan: value.get("uninstall").map(|plan| UninstallPlan {
                paths: plan
                    .get("paths")
                    .and_then(Value::as_array)
                    .map(|paths| {
                        paths
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default(),
                cli_command_path: plan
                    .get("cliCommandPath")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                has_background_service: plan.get("hasBackgroundService").and_then(Value::as_bool)
                    == Some(true),
                is_packaged: plan.get("isPackaged").and_then(Value::as_bool) != Some(false),
            }),
            uninstall_open: false,
            uninstall_text: String::new(),
            uninstall_running: false,
        }
    }

    pub fn uninstall_confirmed(&self) -> bool {
        self.uninstall_text.trim() == UNINSTALL_PHRASE
    }

    pub fn set_uninstall_open(&mut self, open: bool) {
        if !self.uninstall_running {
            self.uninstall_open = open;
            self.uninstall_text.clear();
        }
    }

    pub fn confirm_uninstall(&mut self, on_action: &OnAction) {
        if !self.uninstall_running && self.uninstall_confirmed() {
            self.uninstall_running = true;
            on_action(AboutAction::Uninstall);
        }
    }

    pub fn loading() -> Self {
        let mut model = Self::recorded();
        model.licenses = LicensesState::Loading;
        model
    }

    pub fn failed(message: &str) -> Self {
        let mut model = Self::recorded();
        model.licenses = LicensesState::Failed(message.to_owned());
        model
    }

    pub fn empty_licenses() -> Self {
        let mut model = Self::recorded();
        model.licenses = LicensesState::Loaded(Vec::new());
        model
    }

    pub fn can_read(&self) -> bool {
        self.access == AccessState::Ready
    }

    pub fn filtered_licenses(&self) -> Vec<LicenseEntry> {
        match &self.licenses {
            LicensesState::Loaded(entries) => filter_license_entries(entries, &self.query),
            _ => Vec::new(),
        }
    }

    pub fn license_count_label(&self) -> String {
        let total = match &self.licenses {
            LicensesState::Loaded(entries) => entries.len(),
            _ => 0,
        };
        let filtered = self.filtered_licenses().len();
        if filtered == total {
            if total == 1 {
                "1 notice".to_owned()
            } else {
                format!("{total} notices")
            }
        } else {
            format!("{filtered} of {total}")
        }
    }

    pub fn copy_version(&self, on_action: &OnAction) {
        on_action(AboutAction::CopyVersion(self.version.clone()));
    }

    pub fn update_button_label(&self) -> String {
        if self.update.downloaded_version.is_some() {
            return copy::INSTALL.to_owned();
        }
        if self.update.available_version.is_some() {
            return copy::DOWNLOAD.to_owned();
        }
        match self.update.status.as_str() {
            "checking" => copy::CHECKING.to_owned(),
            "downloading" => copy::DOWNLOADING.to_owned(),
            "up-to-date" => copy::UP_TO_DATE.to_owned(),
            _ => copy::CHECK_FOR_UPDATES.to_owned(),
        }
    }

    pub fn update_description(&self) -> String {
        if self.update.available_version.is_some() || self.update.downloaded_version.is_some() {
            copy::UPDATE_AVAILABLE.to_owned()
        } else {
            copy::CURRENT_VERSION_DESCRIPTION.to_owned()
        }
    }

    pub fn update_button_enabled(&self) -> bool {
        self.update.downloaded_version.is_some()
            || self.update.available_version.is_some()
            || (self.update.enabled
                && !matches!(self.update.status.as_str(), "checking" | "downloading"))
    }

    pub fn click_update(&self, on_action: &OnAction) {
        if self.update.downloaded_version.is_some() {
            on_action(AboutAction::InstallUpdate);
        } else if self.update.available_version.is_some() {
            on_action(AboutAction::DownloadUpdate);
        } else if self.update.enabled {
            on_action(AboutAction::CheckForUpdates);
        }
    }

    pub fn open_link(&self, url: String, on_action: &OnAction) {
        if !url.is_empty() {
            on_action(AboutAction::OpenLink(url));
        }
    }

    pub fn show_licenses(&mut self, on_action: &OnAction) {
        self.licences_view = true;
        on_action(AboutAction::ShowLicenses);
    }

    pub fn show_about(&mut self, on_action: &OnAction) {
        self.licences_view = false;
        on_action(AboutAction::ShowAbout);
    }

    pub fn open_search(&mut self, on_action: &OnAction) {
        self.search_open = true;
        on_action(AboutAction::SetSearchOpen(true));
    }

    pub fn escape_search(&mut self, on_action: &OnAction) {
        self.query.clear();
        self.search_open = false;
        on_action(AboutAction::SetQuery(String::new()));
        on_action(AboutAction::SetSearchOpen(false));
    }

    pub fn set_query(&mut self, query: String, on_action: &OnAction) {
        self.query = query.clone();
        on_action(AboutAction::SetQuery(query));
    }

    pub fn toggle_license(&mut self, key: String, on_action: &OnAction) {
        if self.open_entry.as_deref() == Some(key.as_str()) {
            self.open_entry = None;
        } else {
            self.open_entry = Some(key.clone());
        }
        on_action(AboutAction::ToggleLicense(key));
    }

    pub fn retry_licenses(&self, on_action: &OnAction) {
        on_action(AboutAction::RetryLicenses);
    }
}

fn decode_manifest(value: &Value) -> Result<Vec<LicenseEntry>, String> {
    if value.get("schemaVersion").and_then(Value::as_u64) != Some(1) {
        return Err(copy::LICENSE_MANIFEST_BAD_FORMAT.to_owned());
    }
    let Some(entries) = value.get("entries").and_then(Value::as_array) else {
        return Err(copy::LICENSE_MANIFEST_BAD_FORMAT.to_owned());
    };
    let mut decoded = Vec::with_capacity(entries.len());
    let mut keys = std::collections::HashSet::new();
    for (index, entry) in entries.iter().enumerate() {
        let number = index + 1;
        let Some(object) = entry.as_object() else {
            return Err(copy::LICENSE_ENTRY_NOT_OBJECT.replace("{number}", &number.to_string()));
        };
        let bundles = object
            .get("bundles")
            .and_then(Value::as_array)
            .filter(|bundles| {
                !bundles.is_empty() && bundles.iter().all(|bundle| bundle.is_string())
            })
            .map(|bundles| {
                bundles
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .ok_or_else(|| copy::LICENSE_ENTRY_INVALID.replace("{number}", &number.to_string()))?;
        let kind = match object.get("kind").and_then(Value::as_str) {
            Some("custom") => "custom",
            Some("package") => "package",
            _ => {
                return Err(copy::LICENSE_ENTRY_INVALID.replace("{number}", &number.to_string()));
            }
        };
        let license = object
            .get("license")
            .and_then(Value::as_str)
            .ok_or_else(|| copy::LICENSE_ENTRY_INVALID.replace("{number}", &number.to_string()))?
            .to_owned();
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| copy::LICENSE_ENTRY_INVALID.replace("{number}", &number.to_string()))?
            .to_owned();
        let notice_text = object
            .get("noticeText")
            .and_then(Value::as_str)
            .ok_or_else(|| copy::LICENSE_ENTRY_INVALID.replace("{number}", &number.to_string()))?
            .to_owned();
        let version = match object.get("version") {
            Some(Value::Null) => None,
            Some(Value::String(version)) => Some(version.clone()),
            _ => {
                return Err(copy::LICENSE_ENTRY_INVALID.replace("{number}", &number.to_string()));
            }
        };
        let source_url = match object.get("sourceUrl") {
            Some(Value::Null) => None,
            Some(Value::String(url)) if is_http_url(url) => Some(url.clone()),
            _ => {
                return Err(copy::LICENSE_ENTRY_INVALID.replace("{number}", &number.to_string()));
            }
        };
        let entry = LicenseEntry {
            kind: kind.to_owned(),
            name,
            version,
            license,
            bundles,
            source_url,
            notice_text,
        };
        let key = third_party_license_entry_key(&entry);
        if !keys.insert(key.clone()) {
            return Err(copy::LICENSE_MANIFEST_DUPLICATE.replace("{key}", &key));
        }
        decoded.push(entry);
    }
    Ok(decoded)
}

fn is_http_url(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

/// `filterThirdPartyLicenseEntries` from `packages/shared/src/thirdPartyLicenses.ts`.
pub fn filter_license_entries(entries: &[LicenseEntry], query: &str) -> Vec<LicenseEntry> {
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|term| term.to_lowercase())
        .collect();
    if terms.is_empty() {
        return entries.to_vec();
    }
    entries
        .iter()
        .filter(|entry| {
            let mut searchable = vec![
                entry.name.clone(),
                entry.version.clone().unwrap_or_default(),
                entry.license.clone(),
            ];
            searchable.extend(entry.bundles.iter().cloned());
            let searchable = searchable.join(" ").to_lowercase();
            terms.iter().all(|term| searchable.contains(term))
        })
        .cloned()
        .collect()
}

/// `formatLicenseBundles` from `packages/shared/src/thirdPartyLicenses.ts`.
pub fn format_license_bundles(bundles: &[String]) -> String {
    bundles
        .iter()
        .map(|bundle| match bundle.as_str() {
            "android" => copy::BUNDLE_ANDROID.to_owned(),
            "assets" => copy::BUNDLE_ASSETS.to_owned(),
            "desktop" => copy::BUNDLE_DESKTOP.to_owned(),
            "device-tools" => copy::BUNDLE_DEVICE_TOOLS.to_owned(),
            "ios" => copy::BUNDLE_IOS.to_owned(),
            "mobile" => copy::BUNDLE_MOBILE.to_owned(),
            "server" => copy::BUNDLE_SERVER.to_owned(),
            "web" => copy::BUNDLE_WEB.to_owned(),
            other => other.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// `thirdPartyLicenseEntryKey` from `packages/shared/src/thirdPartyLicenses.ts`.
pub fn third_party_license_entry_key(entry: &LicenseEntry) -> String {
    let json = serde_json::to_string(&json!([entry.kind, entry.name, entry.version.as_deref()]))
        .unwrap_or_default();
    encode_uri_component(&json)
}

fn encode_uri_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            )
        {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: AboutModel,
    on_action: OnAction,
) -> Task<Result<(AnyWindowHandle, Entity<AboutScreen>)>> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: Default::default(),
            size: size(px(900.0), px(820.0)),
        })),
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, move |_, cx| {
        let theme = theme.clone();
        let model = model.clone();
        let on_action = Arc::clone(&on_action);
        cx.new(move |_| AboutScreen::new(theme, model, on_action))
    })
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "S3";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
