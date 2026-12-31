//! Settings → About and open-source licences (S3, #4167), following the web panels
//! `_chat.settings.about.tsx` (rendering `AboutSettingsPanel`), `AboutVersionTitle.tsx` and
//! `OpenSourceLicenses.tsx`.
//!
//! State comes from `fixture.json` in this folder; no secret, real name or real path is recorded
//! there. Colours, text sizes and radii come from `crate::theme::Theme` (F2); controls follow the
//! F3 `crate::ui` contract, private here until F3 is wired so the screen stays testable like F8.
//! Every interaction goes through one `AboutAction` callback (the F4 server calls). The licence
//! manifest loads on each visit and retries on demand, so a failed load never stays stuck.

pub mod strings;

use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Value, json};

use crate::theme::Theme;

pub use strings as copy;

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
        self.update.enabled
            && !matches!(self.update.status.as_str(), "checking" | "downloading")
            && self.update.downloaded_version.is_none()
            && self.update.available_version.is_none()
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

pub struct AboutScreen {
    theme: Theme,
    model: AboutModel,
    on_action: OnAction,
}

impl AboutScreen {
    pub fn new(theme: Theme, model: AboutModel, on_action: OnAction) -> Self {
        Self {
            theme,
            model,
            on_action,
        }
    }

    pub fn model(&self) -> &AboutModel {
        &self.model
    }

    fn emit(&self, action: AboutAction) {
        (self.on_action)(action);
    }

    fn button(
        &self,
        id: &'static str,
        label: impl Into<SharedString>,
        theme: &Theme,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        div()
            .id(SharedString::from(id))
            .px_2()
            .py_1()
            .rounded(theme.sizes.radius_sm)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.secondary)
            .text_color(theme.colors.secondary_foreground)
            .text_size(theme.typography.text_2xs)
            .cursor_pointer()
            .child(label.into())
            .on_click(
                cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                    on_click(this, cx);
                }),
            )
            .into_any_element()
    }

    fn row(
        &self,
        theme: &Theme,
        title: impl IntoElement,
        description: String,
        control: Option<AnyElement>,
    ) -> AnyElement {
        let mut row = div()
            .flex()
            .justify_between()
            .items_center()
            .gap_4()
            .py_3()
            .border_b_1()
            .border_color(theme.colors.border)
            .child(
                div().flex().flex_col().gap_1().child(title).child(
                    div()
                        .text_size(theme.typography.text_2xs)
                        .text_color(theme.colors.muted_foreground)
                        .child(description),
                ),
            );
        if let Some(control) = control {
            row = row.child(control);
        }
        row.into_any_element()
    }

    fn section(&self, theme: &Theme, title: &'static str, rows: Vec<AnyElement>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_size(theme.typography.text_2xs)
                    .text_color(theme.colors.muted_foreground)
                    .child(title),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .rounded(theme.sizes.radius_xl)
                    .border_1()
                    .border_color(theme.colors.border)
                    .bg(theme.colors.card)
                    .px_4()
                    .children(rows),
            )
            .into_any_element()
    }

    fn render_about(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut rows: Vec<AnyElement> = Vec::new();
        if let Some(organization) = &self.model.organization {
            let control = organization.support_url.clone().map(|url| {
                self.button(
                    "about-support",
                    copy::GET_HELP,
                    theme,
                    cx,
                    move |this, _| {
                        this.emit(AboutAction::OpenLink(url.clone()));
                    },
                )
            });
            rows.push(
                self.row(
                    theme,
                    div().child(copy::ORGANIZATION),
                    copy::ORGANIZATION_DESCRIPTION
                        .replace("{organization}", &organization.organization),
                    control,
                ),
            );
        }
        let version = self.model.version.clone();
        let version_control = self.button(
            "about-version",
            version.clone(),
            theme,
            cx,
            move |this, _| {
                this.emit(AboutAction::CopyVersion(version.clone()));
            },
        );
        let update = self.button(
            "about-update",
            self.model.update_button_label(),
            theme,
            cx,
            |this, _| this.model.click_update(&this.on_action),
        );
        rows.push(self.row(
            theme,
            div().child(copy::VERSION).child(version_control),
            self.model.update_description(),
            Some(update),
        ));
        if self.model.welcome_available {
            rows.push(self.row(
                theme,
                div().child(copy::WELCOME_PAGE),
                copy::WELCOME_DESCRIPTION.to_owned(),
                Some(
                    self.button("about-welcome", copy::OPEN, theme, cx, |this, _| {
                        this.emit(AboutAction::OpenLink("ortres://welcome".to_owned()));
                    }),
                ),
            ));
        }
        let mut sections = vec![self.section(theme, copy::APP, rows)];

        let privacy = self.model.privacy_url.clone();
        let legal = vec![
            self.row(
                theme,
                div().child(copy::PRIVACY_POLICY),
                copy::PRIVACY_DESCRIPTION.to_owned(),
                Some(self.button(
                    "about-privacy",
                    copy::VIEW_POLICY,
                    theme,
                    cx,
                    move |this, _| {
                        this.model.open_link(privacy.clone(), &this.on_action);
                    },
                )),
            ),
            self.row(
                theme,
                div().child(copy::OPEN_SOURCE_LICENSES),
                copy::LICENSES_DESCRIPTION.to_owned(),
                Some(self.button(
                    "about-licenses",
                    copy::VIEW_LICENSES,
                    theme,
                    cx,
                    |this, cx| {
                        this.model.show_licenses(&this.on_action);
                        cx.notify();
                    },
                )),
            ),
        ];
        sections.push(self.section(theme, copy::LEGAL, legal));
        div()
            .flex()
            .flex_col()
            .gap_6()
            .children(sections)
            .into_any_element()
    }

    fn render_licenses(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut rows: Vec<AnyElement> = Vec::new();
        let header = div()
            .flex()
            .items_center()
            .gap_2()
            .py_2()
            .child(
                self.button("licenses-back", copy::ABOUT, theme, cx, |this, cx| {
                    this.model.show_about(&this.on_action);
                    cx.notify();
                }),
            )
            .child(self.button(
                "licenses-search-toggle",
                copy::SEARCH_LICENSES,
                theme,
                cx,
                |this, cx| {
                    this.model.open_search(&this.on_action);
                    cx.notify();
                },
            ))
            .child(self.model.license_count_label());
        rows.push(header.into_any_element());
        if self.model.search_open {
            rows.push(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .py_2()
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded(theme.sizes.radius_sm)
                            .border_1()
                            .border_color(theme.colors.border)
                            .text_color(if self.model.query.is_empty() {
                                theme.colors.muted_foreground
                            } else {
                                theme.colors.foreground
                            })
                            .child(if self.model.query.is_empty() {
                                copy::SEARCH_OPEN_SOURCE_LICENSES.to_owned()
                            } else {
                                self.model.query.clone()
                            }),
                    )
                    .child(self.button(
                        "licenses-search-clear",
                        copy::CLEAR_SEARCH,
                        theme,
                        cx,
                        |this, cx| {
                            this.model.escape_search(&this.on_action);
                            cx.notify();
                        },
                    ))
                    .into_any_element(),
            );
        }
        match &self.model.licenses {
            LicensesState::Loading => {
                rows.push(
                    div()
                        .py_4()
                        .text_color(theme.colors.muted_foreground)
                        .child(copy::LOADING_LICENSES)
                        .into_any_element(),
                );
            }
            LicensesState::Failed(message) => {
                let message = message.clone();
                rows.push(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .py_4()
                        .child(copy::LICENSES_UNAVAILABLE)
                        .child(
                            div()
                                .text_size(theme.typography.text_2xs)
                                .text_color(theme.colors.muted_foreground)
                                .child(message),
                        )
                        .child(self.button(
                            "licenses-retry",
                            copy::TRY_AGAIN,
                            theme,
                            cx,
                            |this, _| {
                                this.model.retry_licenses(&this.on_action);
                            },
                        ))
                        .into_any_element(),
                );
            }
            LicensesState::Loaded(entries) => {
                let filtered = self.model.filtered_licenses();
                if filtered.is_empty() {
                    rows.push(
                        div()
                            .py_6()
                            .flex()
                            .justify_center()
                            .text_color(theme.colors.muted_foreground)
                            .child(copy::NO_MATCHING_LICENSES)
                            .into_any_element(),
                    );
                } else {
                    for entry in filtered {
                        let key = third_party_license_entry_key(&entry);
                        let open = self.model.open_entry.as_deref() == Some(key.as_str());
                        let entry_clone = entry.clone();
                        let key_clone = key.clone();
                        rows.push(
                            div()
                                .flex()
                                .justify_between()
                                .items_center()
                                .gap_2()
                                .py_2()
                                .border_b_1()
                                .border_color(theme.colors.border)
                                .child(
                                    div()
                                        .id(SharedString::from(format!("license-{key}")))
                                        .cursor_pointer()
                                        .flex()
                                        .gap_2()
                                        .child(entry.name.clone())
                                        .child(entry.version.clone().unwrap_or_default())
                                        .child(format!(
                                            "{} · {}",
                                            entry.license,
                                            format_license_bundles(&entry.bundles)
                                        ))
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _: &mut Window, cx| {
                                                this.model.toggle_license(
                                                    key_clone.clone(),
                                                    &this.on_action,
                                                );
                                                cx.notify();
                                            },
                                        )),
                                )
                                .child(if let Some(url) = entry_clone.source_url.clone() {
                                    self.button(
                                        "license-source",
                                        copy::PROJECT_SOURCE,
                                        theme,
                                        cx,
                                        move |this, _| {
                                            this.emit(AboutAction::OpenLink(url.clone()));
                                        },
                                    )
                                } else {
                                    div().into_any_element()
                                })
                                .into_any_element(),
                        );
                        if open {
                            rows.push(
                                div()
                                    .py_2()
                                    .text_color(theme.colors.foreground)
                                    .child(entry.notice_text)
                                    .into_any_element(),
                            );
                        }
                    }
                }
                let _ = entries;
            }
        }
        self.section(theme, copy::THIRD_PARTY_NOTICES, rows)
    }
}

impl Render for AboutScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let body_size = theme.typography.interface_size;
        if !self.model.can_read() {
            let message = match &self.model.access {
                AccessState::Disconnected => copy::CONNECT_DISCONNECTED.to_owned(),
                AccessState::Checking => copy::CHECKING_ACCESS.to_owned(),
                AccessState::Denied(message) => message.clone(),
                AccessState::Ready => String::new(),
            };
            return div()
                .id("settings-about")
                .size_full()
                .bg(theme.colors.background)
                .text_color(theme.colors.foreground)
                .text_size(body_size)
                .p_8()
                .child(
                    div()
                        .text_color(theme.colors.muted_foreground)
                        .child(message),
                );
        }
        let content = if self.model.licences_view {
            self.render_licenses(&theme, cx)
        } else {
            self.render_about(&theme, cx)
        };
        div()
            .id("settings-about")
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .text_size(body_size)
            .child(
                div()
                    .max_w(px(900.0))
                    .mx_auto()
                    .p_6()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        div()
                            .text_size(px(20.0))
                            .child(if self.model.licences_view {
                                copy::THIRD_PARTY_NOTICES
                            } else {
                                copy::ABOUT
                            }),
                    )
                    .child(content),
            )
    }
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
