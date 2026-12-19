#![allow(dead_code)]
#![allow(clippy::type_complexity)]
//! Port of `packages/provider-cursor/src/server/sdk.ts`.

use std::fmt;
use std::sync::{Arc, LazyLock, Mutex};

use serde_json::Value;

pub const CURSOR_SDK_ERROR_KIND: &str = "@ortres/provider-cursor/sdkErrorKind";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorSdkErrorKind {
    AuthenticationError,
    ConfigurationError,
    CursorSdkError,
}

impl CursorSdkErrorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AuthenticationError => "AuthenticationError",
            Self::ConfigurationError => "ConfigurationError",
            Self::CursorSdkError => "CursorSdkError",
        }
    }
}

impl std::str::FromStr for CursorSdkErrorKind {
    type Err = ();
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "AuthenticationError" => Ok(Self::AuthenticationError),
            "ConfigurationError" => Ok(Self::ConfigurationError),
            "CursorSdkError" => Ok(Self::CursorSdkError),
            _ => Err(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorSdkError {
    pub message: String,
    pub kind: Option<CursorSdkErrorKind>,
    pub class: Option<CursorSdkErrorKind>,
}

impl CursorSdkError {
    pub fn new(message: &str) -> Self {
        Self {
            message: message.to_owned(),
            kind: None,
            class: None,
        }
    }
}

impl fmt::Display for CursorSdkError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CursorSdkError {}

pub fn tag_cursor_sdk_error(
    error: &mut CursorSdkError,
    kind: CursorSdkErrorKind,
) -> &mut CursorSdkError {
    error.kind = Some(kind);
    error
}

pub fn get_cursor_sdk_error_kind(cause: Option<&CursorSdkError>) -> Option<CursorSdkErrorKind> {
    let cause = cause?;
    if let Some(tagged) = cause.kind {
        return Some(tagged);
    }
    if sdk_loaded() {
        return cause.class;
    }
    None
}

fn sdk_loaded() -> bool {
    sdk()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .is_some()
}

fn sdk() -> &'static Mutex<Option<Arc<Value>>> {
    &SDK
}

fn sqlite() -> &'static Mutex<Option<Arc<Value>>> {
    &SQLITE
}

static SDK: LazyLock<Mutex<Option<Arc<Value>>>> = LazyLock::new(|| Mutex::new(None));
static SQLITE: LazyLock<Mutex<Option<Arc<Value>>>> = LazyLock::new(|| Mutex::new(None));

type Loader = Box<dyn Fn(&str) -> Result<Arc<Value>, CursorSdkError> + Send + Sync>;

static LOADER: LazyLock<Mutex<Option<Loader>>> = LazyLock::new(|| Mutex::new(None));

pub fn require_cursor_sdk(module_id: &str) -> Result<Arc<Value>, CursorSdkError> {
    let loader = LOADER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match loader.as_ref() {
        Some(loader) => loader(module_id),
        None => Err(CursorSdkError::new("")),
    }
}

pub fn load_cursor_sdk() -> Result<Arc<Value>, CursorSdkError> {
    if let Some(module) = sdk()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
    {
        return Ok(module);
    }
    let _ = std::env::var_os("ORTRES_STARTUP_PROFILE_DIR");
    let module = require_cursor_sdk("@cursor/sdk")?;
    *sdk()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::clone(&module));

    Ok(module)
}

pub fn load_cursor_sqlite() -> Result<Arc<Value>, CursorSdkError> {
    if let Some(module) = sqlite()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
    {
        return Ok(module);
    }
    let _ = std::env::var_os("ORTRES_STARTUP_PROFILE_DIR");
    let module = require_cursor_sdk("@cursor/sdk/sqlite")?;
    *sqlite()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::clone(&module));
    Ok(module)
}

pub fn is_cursor_sdk_error(cause: Option<&CursorSdkError>, kind: CursorSdkErrorKind) -> bool {
    if let Some(cause) = cause {
        if let Some(tagged) = cause.kind
            && (tagged == kind
                || (kind == CursorSdkErrorKind::CursorSdkError
                    && matches!(
                        tagged,
                        CursorSdkErrorKind::AuthenticationError
                            | CursorSdkErrorKind::ConfigurationError
                    )))
        {
            return true;
        }
        if sdk_loaded() && cause.class == Some(kind) {
            return true;
        }
    }
    false
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {

    use std::str::FromStr;

    use serde_json::json;

    use super::*;

    static TEST_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

    struct Fixture {
        sdk: Arc<Value>,
        sqlite: Arc<Value>,
        calls: Arc<Mutex<Vec<String>>>,
        require_sdk: Arc<dyn Fn(&str) -> Result<Arc<Value>, CursorSdkError> + Send + Sync>,
    }

    fn reset() {
        *SDK.lock().unwrap() = None;
        *SQLITE.lock().unwrap() = None;
        *LOADER.lock().unwrap() = None;
    }

    fn install_fixture(fail_first_sdk: bool, fail_first_sqlite: bool) -> Fixture {
        reset();
        let sdk = Arc::new(json!({"name": "sdk"}));
        let sqlite = Arc::new(json!({"name": "sqlite"}));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let calls_for_loader = Arc::clone(&calls);
        let sdk_for_loader = Arc::clone(&sdk);
        let sqlite_for_loader = Arc::clone(&sqlite);
        let next_failure = Arc::new(std::sync::Mutex::new((fail_first_sdk, fail_first_sqlite)));
        let failure = CursorSdkError::new("missing native chunk");
        let require_sdk = Arc::new(move |id: &str| -> Result<Arc<Value>, CursorSdkError> {
            calls_for_loader.lock().unwrap().push(id.to_owned());
            let mut state = next_failure.lock().unwrap();
            if id == "@cursor/sdk" {
                if state.0 {
                    state.0 = false;
                    return Err(failure.clone());
                }
                Ok(Arc::clone(&sdk_for_loader))
            } else {
                if state.1 {
                    state.1 = false;
                    return Err(failure.clone());
                }
                Ok(Arc::clone(&sqlite_for_loader))
            }
        });
        let loader = Arc::clone(&require_sdk);
        *LOADER.lock().unwrap() = Some(Box::new(move |id| loader(id)));
        Fixture {
            sdk,
            sqlite,
            calls,
            require_sdk,
        }
    }

    #[test]
    fn loads_on_demand_shares_exports_across_callers_and_leaves_sqlite_unloaded() {
        let _guard = TEST_LOCK.lock().unwrap();
        let fixture = install_fixture(false, false);
        assert!(fixture.calls.lock().unwrap().is_empty());
        assert!(!is_cursor_sdk_error(
            Some(&CursorSdkError::new("unloaded")),
            CursorSdkErrorKind::CursorSdkError
        ));
        let first = load_cursor_sdk().expect("sdk");
        let second = load_cursor_sdk().expect("sdk shared");
        assert_eq!(first, fixture.sdk);
        assert_eq!(second, fixture.sdk);
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(*fixture.calls.lock().unwrap(), vec!["@cursor/sdk"]);
        let mut error = CursorSdkError::new("same class");
        error.class = Some(CursorSdkErrorKind::CursorSdkError);
        assert!(is_cursor_sdk_error(
            Some(&error),
            CursorSdkErrorKind::CursorSdkError
        ));
        assert_eq!(load_cursor_sqlite().expect("sqlite"), fixture.sqlite);
        assert_eq!(load_cursor_sqlite().expect("sqlite shared"), fixture.sqlite);
        assert_eq!(
            *fixture.calls.lock().unwrap(),
            vec!["@cursor/sdk", "@cursor/sdk/sqlite"]
        );
        drop(fixture.require_sdk);
    }

    #[test]
    fn surfaces_failed_loads_and_permits_a_later_retry_without_caching_partial_exports() {
        let _guard = TEST_LOCK.lock().unwrap();
        let fixture = install_fixture(true, true);
        let failure = load_cursor_sdk().expect_err("first sdk load fails");
        assert_eq!(failure.message, "missing native chunk");
        assert!(!is_cursor_sdk_error(
            Some(&failure),
            CursorSdkErrorKind::CursorSdkError
        ));
        assert_eq!(load_cursor_sdk().expect("retry sdk"), fixture.sdk);
        let sqlite_failure = load_cursor_sqlite().expect_err("first sqlite load fails");
        assert_eq!(sqlite_failure.message, "missing native chunk");
        assert_eq!(load_cursor_sqlite().expect("retry sqlite"), fixture.sqlite);
        assert_eq!(fixture.calls.lock().unwrap().len(), 4);
    }

    #[test]
    fn tags_and_classifies_error_kinds() {
        let _guard = TEST_LOCK.lock().unwrap();
        assert_eq!(
            get_cursor_sdk_error_kind(Some(&CursorSdkError::new("plain"))),
            None
        );
        let mut error = CursorSdkError::new("tagged");
        tag_cursor_sdk_error(&mut error, CursorSdkErrorKind::AuthenticationError);
        assert_eq!(
            get_cursor_sdk_error_kind(Some(&error)),
            Some(CursorSdkErrorKind::AuthenticationError)
        );
        reset();
        assert!(is_cursor_sdk_error(
            Some(&error),
            CursorSdkErrorKind::CursorSdkError
        ));
        assert_eq!(CursorSdkErrorKind::from_str(CURSOR_SDK_ERROR_KIND), Err(()));
        assert_eq!(
            CursorSdkErrorKind::from_str("ConfigurationError"),
            Ok(CursorSdkErrorKind::ConfigurationError)
        );
    }
}
