#![allow(dead_code)]
//! Port of `apps/server/src/assets/NativeAppIconResolver.ts`.
//!
//! `ServerConfig.providerStatusCacheDir` is not ported in Rust yet (#1021), so the
//! cache directory, platform and home directory are passed to `make`/`layer`
//! explicitly, matching the TS `HostProcess` references used by its tests.

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use uuid::Uuid;

use ortres_paths::expand_home_path;
use ortres_shared::js_text::js_trim;

use crate::workspace_paths::path_join;

pub const ICON_SIZE: u32 = 128;
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
pub const RESOLUTION_CACHE_TTL: Duration = Duration::from_secs(3600);
pub const RESOLUTION_CACHE_MAX_ENTRIES: usize = 256;

type CommandFuture = Pin<Box<dyn Future<Output = Result<String, String>> + Send>>;
type CommandRunner = Arc<dyn Fn(&str, Vec<String>) -> CommandFuture + Send + Sync>;

struct CacheEntry {
    value: Option<String>,
    expires_at: Instant,
    inserted_at: Instant,
}

/// `NativeAppIconResolver` service. Resolution limits uncached work to two
/// concurrent calls and caches successful results for one hour.
#[derive(Clone)]
pub struct NativeAppIconResolver {
    platform: String,
    home_directory: String,
    provider_status_cache_dir: std::path::PathBuf,
    command_runner: CommandRunner,
    resolution_semaphore: Arc<Semaphore>,
    resolution_cache: Arc<Mutex<HashMap<String, CacheEntry>>>,
}

/// `appCacheKey`.
fn app_cache_key(app: &Value) -> String {
    serde_json::to_string(app).unwrap_or_default()
}

/// `appFromCacheKey`.
fn app_from_cache_key(key: &str) -> Value {
    serde_json::from_str(key).unwrap_or(Value::Null)
}

/// `existingFile`.
async fn existing_file(file_path: &str) -> Result<Option<String>, String> {
    match tokio::fs::metadata(file_path).await {
        Ok(metadata) if metadata.is_file() => Ok(Some(file_path.to_string())),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

/// `commandOutput`.
async fn command_output(
    command_runner: &CommandRunner,
    command: &str,
    args: Vec<String>,
) -> Result<String, String> {
    let future = command_runner(command, args);
    match tokio::time::timeout(COMMAND_TIMEOUT, future).await {
        Ok(result) => result,
        Err(_) => Err("command timed out".to_string()),
    }
}

/// `plistValue`.
async fn plist_value(command_runner: &CommandRunner, info_plist_path: &str, key: &str) -> String {
    match command_output(
        command_runner,
        "/usr/bin/plutil",
        vec![
            "-extract".to_string(),
            key.to_string(),
            "raw".to_string(),
            "-o".to_string(),
            "-".to_string(),
            info_plist_path.to_string(),
        ],
    )
    .await
    {
        Ok(value) => js_trim(&value).to_string(),
        Err(_) => String::new(),
    }
}

/// `escapeSpotlightString`.
fn escape_spotlight_string(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        if matches!(character, '\\' | '\'' | '*' | '?') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// `containsControlCharacter`.
fn contains_control_character(value: &str) -> bool {
    value
        .chars()
        .any(|character| (character as u32) <= 31 || (character as u32) == 127)
}

fn basename_without_app(value: &str) -> &str {
    let trimmed = value.trim_end_matches(['/', '\\']);
    let name = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    name.strip_suffix(".app").unwrap_or(name)
}

/// `resolveApplicationPath`.
async fn resolve_application_path(
    resolver: &NativeAppIconResolver,
    app: &Value,
) -> Result<Option<String>, String> {
    let tag = app.get("_tag").and_then(Value::as_str).unwrap_or("");
    if tag == "app-path" {
        let raw_path = app.get("path").and_then(Value::as_str).unwrap_or("");
        let app_path = expand_home_path(raw_path, &resolver.home_directory);
        return Ok(
            if Path::new(&app_path).is_absolute() && app_path.ends_with(".app") {
                Some(app_path)
            } else {
                None
            },
        );
    }
    let query = if tag == "app-id" {
        let app_id = app.get("appId").and_then(Value::as_str).unwrap_or("");
        format!("kMDItemCFBundleIdentifier == '{app_id}'")
    } else {
        let display_name = app.get("displayName").and_then(Value::as_str).unwrap_or("");
        format!(
            "kMDItemContentType == 'com.apple.application-bundle' && kMDItemDisplayName == '{}'",
            escape_spotlight_string(display_name)
        )
    };
    let spotlight_output =
        command_output(&resolver.command_runner, "/usr/bin/mdfind", vec![query]).await?;
    let candidates: Vec<String> = spotlight_output
        .split(['\r', '\n'])
        .map(js_trim)
        .filter(|value| value.ends_with(".app"))
        .map(str::to_string)
        .collect();
    let matching_candidates = if tag == "app-id" {
        candidates.clone()
    } else {
        let display_name = app
            .get("displayName")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        candidates
            .iter()
            .filter(|value| basename_without_app(value).to_lowercase() == display_name)
            .cloned()
            .collect()
    };
    let ranked_candidates = if matching_candidates.is_empty() {
        candidates
    } else {
        matching_candidates
    };
    let mut most_recently_used: Option<(String, String)> = None;
    for candidate in ranked_candidates {
        let last_used = match command_output(
            &resolver.command_runner,
            "/usr/bin/mdls",
            vec![
                "-raw".to_string(),
                "-name".to_string(),
                "kMDItemLastUsedDate".to_string(),
                candidate.clone(),
            ],
        )
        .await
        {
            Ok(value) => js_trim(&value).to_string(),
            Err(_) => String::new(),
        };
        let replace = match &most_recently_used {
            None => true,
            Some((_, previous)) => last_used.as_str() > previous.as_str(),
        };
        if replace {
            most_recently_used = Some((candidate, last_used));
        }
    }
    Ok(most_recently_used.map(|(path, _)| path))
}

fn relative_source(resources_directory: &str, source_icon_path: &str) -> Option<String> {
    let resources = Path::new(resources_directory);
    let source = Path::new(source_icon_path);
    let relative = source.strip_prefix(resources).ok()?;
    let text = relative.to_string_lossy().to_string();
    if text == ".." || text.starts_with("../") || text.starts_with("..\\") {
        return None;
    }
    Some(text)
}

fn base36(mut value: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if value == 0 {
        return "0".to_string();
    }
    let mut output = Vec::new();
    while value > 0 {
        output.push(DIGITS[(value % 36) as usize] as char);
        value /= 36;
    }
    output.iter().rev().collect()
}

fn sha256_hex(text: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(text.as_bytes());
    hex::encode(digest.finalize())
}

/// `resolveNativeAppIconUncached`.
async fn resolve_native_app_icon_uncached(
    resolver: &NativeAppIconResolver,
    app: &Value,
) -> Result<Option<String>, String> {
    let Some(app_path) = resolve_application_path(resolver, app).await? else {
        return Ok(None);
    };
    let canonical_app_path = tokio::fs::canonicalize(&app_path)
        .await
        .map_err(|error| error.to_string())?
        .to_string_lossy()
        .to_string();
    let canonical_app = Path::new(&canonical_app_path);
    let info_plist_path = canonical_app
        .join("Contents")
        .join("Info.plist")
        .to_string_lossy()
        .to_string();
    let resources_directory = canonical_app
        .join("Contents")
        .join("Resources")
        .to_string_lossy()
        .to_string();
    let mut icon_name = plist_value(
        &resolver.command_runner,
        &info_plist_path,
        "CFBundleIconFile",
    )
    .await;
    if icon_name.is_empty() {
        icon_name = plist_value(
            &resolver.command_runner,
            &info_plist_path,
            "CFBundleIconName",
        )
        .await;
    }
    if !icon_name.is_empty() {
        let basename = icon_name.rsplit(['/', '\\']).next().unwrap_or(&icon_name);
        if basename != icon_name {
            return Ok(None);
        }
    }
    let icon_file_name = if icon_name.is_empty() {
        None
    } else if Path::new(&icon_name).extension().is_some() {
        Some(icon_name)
    } else {
        Some(format!("{icon_name}.icns"))
    };
    let resource_entries: Vec<String> = match tokio::fs::read_dir(&resources_directory).await {
        Ok(mut entries) => {
            let mut names = Vec::new();
            while let Ok(Some(entry)) = entries.next_entry().await {
                names.push(entry.file_name().to_string_lossy().to_string());
            }
            names
        }
        Err(_) => Vec::new(),
    };
    let resources_path = Path::new(&resources_directory);
    let mut source_icon_candidate: Option<String> = None;
    if let Some(icon_name) = icon_file_name.as_ref() {
        source_icon_candidate = existing_file(&path_join(&resources_directory, icon_name)).await?;
    }
    if source_icon_candidate.is_none() {
        source_icon_candidate =
            existing_file(&resources_path.join("AppIcon.icns").to_string_lossy()).await?;
    }
    if source_icon_candidate.is_none()
        && let Some(entry) = resource_entries
            .iter()
            .find(|entry| entry.to_lowercase().ends_with(".icns"))
    {
        source_icon_candidate =
            existing_file(&resources_path.join(entry).to_string_lossy()).await?;
    }
    let Some(source_icon_candidate) = source_icon_candidate else {
        return Ok(None);
    };
    let source_icon_path = tokio::fs::canonicalize(&source_icon_candidate)
        .await
        .map_err(|error| error.to_string())?
        .to_string_lossy()
        .to_string();
    if relative_source(&resources_directory, &source_icon_path).is_none() {
        return Ok(None);
    }
    let mut app_version = plist_value(
        &resolver.command_runner,
        &info_plist_path,
        "CFBundleVersion",
    )
    .await;
    if app_version.is_empty() {
        app_version = plist_value(
            &resolver.command_runner,
            &info_plist_path,
            "CFBundleShortVersionString",
        )
        .await;
    }
    let cache_key = sha256_hex(&format!(
        "{canonical_app_path}\0{app_version}\0{source_icon_path}"
    ));
    let cache_directory = resolver.provider_status_cache_dir.join("native-app-icons");
    let cache_path = cache_directory.join(format!("{cache_key}-{ICON_SIZE}.png"));
    let cache_path_text = cache_path.to_string_lossy().to_string();
    if existing_file(&cache_path_text).await?.is_some() {
        return Ok(Some(cache_path_text));
    }
    tokio::fs::create_dir_all(&cache_directory)
        .await
        .map_err(|error| error.to_string())?;
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    let temporary_name = format!(
        ".{cache_key}-{}-{}-{}.png",
        std::process::id(),
        base36(millis),
        Uuid::new_v4()
    );
    let temporary_path = cache_directory.join(temporary_name);
    let temporary_path_text = temporary_path.to_string_lossy().to_string();
    let command_result = command_output(
        &resolver.command_runner,
        "/usr/bin/sips",
        vec![
            "-z".to_string(),
            ICON_SIZE.to_string(),
            ICON_SIZE.to_string(),
            "-s".to_string(),
            "format".to_string(),
            "png".to_string(),
            source_icon_path,
            "--out".to_string(),
            temporary_path_text.clone(),
        ],
    )
    .await;
    let converted = match command_result {
        Ok(_) => tokio::fs::rename(&temporary_path, &cache_path)
            .await
            .map_err(|error| error.to_string()),
        Err(error) => Err(error),
    };
    let _ = tokio::fs::remove_file(&temporary_path).await;
    converted?;
    existing_file(&cache_path_text).await
}

impl NativeAppIconResolver {
    /// `resolve`.
    pub async fn resolve(&self, app: &Value) -> Option<String> {
        if self.platform != "darwin" {
            return None;
        }
        if app.get("_tag").and_then(Value::as_str) == Some("display-name") {
            let display_name = app.get("displayName").and_then(Value::as_str).unwrap_or("");
            if contains_control_character(display_name) {
                return None;
            }
        }
        let key = app_cache_key(app);
        if let Some(cached) = self.cache_get(&key) {
            match cached {
                None => return None,
                Some(cached_path) => match cached_file_exists(&cached_path).await {
                    Ok(true) => return Some(cached_path),
                    Ok(false) => {
                        self.cache_invalidate(&key);
                    }
                    Err(_) => return None,
                },
            }
        }
        self.resolve_uncached_cached(&key, app).await
    }

    async fn resolve_uncached_cached(&self, key: &str, app: &Value) -> Option<String> {
        let permit = match self.resolution_semaphore.clone().acquire_owned().await {
            Ok(permit) => permit,
            Err(_) => return None,
        };
        let _permit = permit;
        match resolve_native_app_icon_uncached(self, app).await {
            Ok(value) => {
                self.cache_insert(key, value.clone());
                value
            }
            Err(_) => None,
        }
    }

    fn cache_get(&self, key: &str) -> Option<Option<String>> {
        let mut cache = self.resolution_cache.lock().ok()?;
        if cache
            .get(key)
            .is_some_and(|entry| Instant::now() >= entry.expires_at)
        {
            cache.remove(key);
            return None;
        }
        cache.get(key).map(|entry| entry.value.clone())
    }

    fn cache_insert(&self, key: &str, value: Option<String>) {
        let Ok(mut cache) = self.resolution_cache.lock() else {
            return;
        };
        let now = Instant::now();
        cache.retain(|_, entry| now < entry.expires_at);
        if !cache.contains_key(key)
            && cache.len() >= RESOLUTION_CACHE_MAX_ENTRIES
            && let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, entry)| entry.inserted_at)
                .map(|(key, _)| key.clone())
        {
            cache.remove(&oldest);
        }
        cache.insert(
            key.to_string(),
            CacheEntry {
                value,
                expires_at: now + RESOLUTION_CACHE_TTL,
                inserted_at: now,
            },
        );
    }

    fn cache_invalidate(&self, key: &str) {
        if let Ok(mut cache) = self.resolution_cache.lock() {
            cache.remove(key);
        }
    }
}

async fn cached_file_exists(file_path: &str) -> Result<bool, String> {
    match tokio::fs::metadata(file_path).await {
        Ok(metadata) => Ok(metadata.is_file()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.to_string()),
    }
}

/// `make`.
pub fn make(
    platform: String,
    home_directory: String,
    provider_status_cache_dir: std::path::PathBuf,
    command_runner: CommandRunner,
) -> NativeAppIconResolver {
    NativeAppIconResolver {
        platform,
        home_directory,
        provider_status_cache_dir,
        command_runner,
        resolution_semaphore: Arc::new(Semaphore::new(2)),
        resolution_cache: Arc::new(Mutex::new(HashMap::new())),
    }
}

/// `layer`.
pub fn layer(
    platform: String,
    home_directory: String,
    provider_status_cache_dir: std::path::PathBuf,
    command_runner: CommandRunner,
) -> NativeAppIconResolver {
    make(
        platform,
        home_directory,
        provider_status_cache_dir,
        command_runner,
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tempfile::tempdir;

    use super::*;

    fn hex_sha256(text: &str) -> String {
        sha256_hex(text)
    }

    /// Port of `NativeAppIconResolver.test.ts`:
    /// "resolves the exact bundle path without Spotlight and caches the converted icon".
    #[tokio::test]
    async fn resolves_the_exact_bundle_path_without_spotlight_and_caches_the_converted_icon() {
        let root = tempdir().unwrap();
        let root_path = root.path().to_path_buf();
        let bundle = root_path.join("Build Output").join("My App.app");
        let resources = bundle.join("Contents").join("Resources");
        tokio::fs::create_dir_all(&resources).await.unwrap();
        tokio::fs::write(resources.join("AppIcon.icns"), "icon")
            .await
            .unwrap();
        let commands: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let runner: CommandRunner = {
            let commands = Arc::clone(&commands);
            Arc::new(move |command: &str, args: Vec<String>| {
                let commands = Arc::clone(&commands);
                let command = command.to_string();
                Box::pin(async move {
                    commands.lock().unwrap().push(command.clone());
                    if command == "/usr/bin/plutil" {
                        return Ok("AppIcon".to_string());
                    }
                    if command == "/usr/bin/sips" {
                        assert_eq!(&args[..3], &["-z", "128", "128"]);
                        let output = args.last().unwrap();
                        tokio::fs::write(output, "converted icon")
                            .await
                            .map_err(|error| error.to_string())?;
                    }
                    Ok(String::new())
                })
            })
        };
        let config_cache_dir = tempdir().unwrap();
        let canonical_bundle = tokio::fs::canonicalize(&bundle)
            .await
            .unwrap()
            .to_string_lossy()
            .to_string();
        let source_icon = Path::new(&canonical_bundle)
            .join("Contents")
            .join("Resources")
            .join("AppIcon.icns")
            .to_string_lossy()
            .to_string();
        let cache_key = hex_sha256(&format!("{canonical_bundle}\0AppIcon\0{source_icon}"));
        let cache_directory = config_cache_dir.path().join("native-app-icons");
        tokio::fs::create_dir_all(&cache_directory).await.unwrap();
        let legacy_icon = cache_directory.join(format!("{cache_key}.png"));
        tokio::fs::write(&legacy_icon, "legacy 64px icon")
            .await
            .unwrap();
        let resolver = make(
            "darwin".to_string(),
            root_path.to_string_lossy().to_string(),
            config_cache_dir.path().to_path_buf(),
            runner,
        );
        let reference = json!({ "_tag": "app-path", "path": bundle.to_string_lossy() });
        let icon = resolver.resolve(&reference).await;
        assert!(icon.is_some());
        let icon = icon.unwrap();
        assert_eq!(
            tokio::fs::read_to_string(&icon).await.unwrap(),
            "converted icon"
        );
        assert_ne!(icon, legacy_icon.to_string_lossy());
        assert_eq!(resolver.resolve(&reference).await, Some(icon.clone()));
        assert_eq!(
            resolver
                .resolve(&json!({
                    "_tag": "app-path",
                    "path": "~/Build Output/My App.app",
                }))
                .await,
            Some(icon)
        );
        assert_eq!(
            commands
                .lock()
                .unwrap()
                .iter()
                .filter(|command| command.as_str() == "/usr/bin/sips")
                .count(),
            1
        );
        assert!(
            !commands
                .lock()
                .unwrap()
                .iter()
                .any(|command| command == "/usr/bin/mdfind")
        );
        assert_eq!(
            resolver
                .resolve(&json!({ "_tag": "app-path", "path": "relative.app" }))
                .await,
            None
        );
        assert_eq!(
            resolver
                .resolve(&json!({
                    "_tag": "app-path",
                    "path": root_path.to_string_lossy(),
                }))
                .await,
            None
        );
    }

    #[tokio::test]
    async fn rejects_non_darwin_and_control_characters_before_running_commands() {
        let commands = Arc::new(Mutex::new(0usize));
        let runner: CommandRunner = {
            let commands = Arc::clone(&commands);
            Arc::new(move |_, _| {
                *commands.lock().unwrap() += 1;
                Box::pin(async { Ok(String::new()) })
            })
        };
        let resolver = make(
            "win32".to_string(),
            "C:\\Users\\test".to_string(),
            std::env::temp_dir(),
            Arc::clone(&runner),
        );
        assert_eq!(
            resolver
                .resolve(&json!({ "_tag": "app-id", "appId": "com.example.app" }))
                .await,
            None
        );
        let darwin = make(
            "darwin".to_string(),
            "C:\\Users\\test".to_string(),
            std::env::temp_dir(),
            runner,
        );
        assert_eq!(
            darwin
                .resolve(&json!({ "_tag": "display-name", "displayName": "Bad\nName" }))
                .await,
            None
        );
        assert_eq!(*commands.lock().unwrap(), 0);
    }

    #[test]
    fn escapes_spotlight_values_and_detects_control_characters() {
        assert_eq!(escape_spotlight_string("A\\B'C*D?E"), "A\\\\B\\'C\\*D\\?E");
        assert_eq!(contains_control_character("normal"), false);
        assert_eq!(contains_control_character("line\nbreak"), true);
        assert_eq!(contains_control_character("delete\u{7f}"), true);
        assert_eq!(contains_control_character("caf\u{e9}"), false);
    }

    #[test]
    fn app_cache_key_round_trips_the_app_reference() {
        let app = json!({ "_tag": "app-id", "appId": "com.example.app" });
        let key = app_cache_key(&app);
        assert_eq!(key, "{\"_tag\":\"app-id\",\"appId\":\"com.example.app\"}");
        assert_eq!(app_from_cache_key(&key), app);
    }
}
