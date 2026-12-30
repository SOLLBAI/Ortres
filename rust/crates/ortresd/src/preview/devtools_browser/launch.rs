//! `chromium.launch` and `chromium.launchPersistentContext`: Playwright's switches and texts.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::time::timeout;

use super::connection::Session;
use super::js_error;
use crate::html_render::headless_chrome::{BrowserCommand, Closer, launch_browser};
use crate::preview::server_browser_page::Error;
use crate::server_browser_contexts::LaunchOptions;

const LAUNCH_TIMEOUT: Duration = Duration::from_secs(180);
const QUIT_TIMEOUT: Duration = Duration::from_secs(30);

const SWITCHES: &[&str] = &[
    "--disable-field-trial-config",
    "--disable-background-networking",
    "--disable-background-timer-throttling",
    "--disable-backgrounding-occluded-windows",
    "--disable-back-forward-cache",
    "--disable-breakpad",
    "--disable-client-side-phishing-detection",
    "--disable-component-extensions-with-background-pages",
    "--disable-component-update",
    "--no-default-browser-check",
    "--disable-default-apps",
    "--disable-dev-shm-usage",
    "--disable-edgeupdater",
    "--disable-extensions",
    "--disable-features=AvoidUnnecessaryBeforeUnloadCheckSync,DestroyProfileOnBrowserClose,\
     DialMediaRouteProvider,GlobalMediaControls,HttpsUpgrades,LensOverlay,MediaRouter,\
     PaintHolding,ThirdPartyStoragePartitioning,BlockOriginHeaderModificationOnRedirect,\
     AvoidCorsURLLoaderRestartOnRedirect,Translate,AutoDeElevate,OptimizationHints,\
     NetworkTimeServiceQuerying,AimEnabled,msForceBrowserSignIn,\
     msEdgeUpdateLaunchServicesPreferredVersion",
    "--enable-features=CDPScreenshotNewSurface",
    "--allow-pre-commit-input",
    "--disable-hang-monitor",
    "--disable-ipc-flooding-protection",
    "--disable-popup-blocking",
    "--disable-prompt-on-repost",
    "--disable-renderer-backgrounding",
    "--disable-updater-scheduler",
    "--force-color-profile=srgb",
    "--metrics-recording-only",
    "--no-first-run",
    "--password-store=basic",
    "--use-mock-keychain",
    "--no-service-autorun",
    "--export-tagged-pdf",
    "--disable-search-engine-choice-screen",
    "--unsafely-disable-devtools-self-xss-warnings",
    "--edge-skip-compat-layer-relaunch",
    "--disable-infobars",
    "--disable-sync",
    "--enable-unsafe-swiftshader",
    "--headless",
    "--hide-scrollbars",
    "--mute-audio",
    "--blink-settings=primaryHoverType=2,availableHoverTypes=2,primaryPointerType=4,availablePointerTypes=4",
];

/// A running browser. Dropping `closer` ends it too.
pub(super) struct Launched {
    pub(super) root: Arc<Session>,
    pub(super) closer: Closer,
}

pub(super) fn arguments(options: &LaunchOptions, persistent: bool, profile: &str) -> Vec<String> {
    let mut args: Vec<String> = SWITCHES.iter().map(|&switch| switch.to_owned()).collect();
    if !options.chromium_sandbox {
        args.push("--no-sandbox".to_owned());
    }
    args.extend(options.args.iter().cloned());
    args.push(format!("--user-data-dir={profile}"));
    args.push("--remote-debugging-pipe".to_owned());
    let start = if persistent {
        "about:blank"
    } else {
        "--no-startup-window"
    };
    args.push(start.to_owned());
    args
}

/// `profile` is kept; without one the browser gets a directory of its own that goes with it.
pub(super) async fn launch(
    options: LaunchOptions,
    profile: Option<String>,
) -> Result<Launched, Error> {
    let path = options.executable_path.clone();
    let looked_up = path.clone();
    let exists = tokio::task::spawn_blocking(move || Path::new(&looked_up).exists()).await;
    if !exists.unwrap_or(true) {
        return Err(js_error(format!(
            "Failed to launch chromium because executable doesn't exist at {path}"
        )));
    }
    let persistent = profile.is_some();
    let env = options.env.clone();
    let command = BrowserCommand {
        executable: path,
        args: Box::new(move |profile: &str| arguments(&options, persistent, profile)),
        env: Some(env),
        profile,
        quit_timeout: QUIT_TIMEOUT,
    };
    let (ready, closer) = launch_browser(command, Box::new(()));
    let devtools = match ready.devtools().await {
        Ok(devtools) => devtools,
        Err(error) => {
            closer.close().await;
            let cause = error.cause.unwrap_or(error.reason);
            return Err(js_error(format!("Failed to launch: Error: {cause}")));
        }
    };
    let root = Session::root(devtools.clone());
    // The first answer shows that Chrome started, or why it did not.
    let answered = timeout(LAUNCH_TIMEOUT, root.call("Browser.getVersion", json!({}))).await;
    match answered {
        Ok(Ok(_)) => Ok(Launched { root, closer }),
        Ok(Err(_)) => {
            let ended = devtools.ended();
            closer.close().await;
            let output = ended.and_then(|error| error.output).unwrap_or_default();
            Err(js_error(launch_failure(&output)))
        }
        Err(_) => {
            closer.close().await;
            Err(Error {
                name: "TimeoutError".to_owned(),
                message: format!("Timeout {}ms exceeded.", LAUNCH_TIMEOUT.as_millis()),
            })
        }
    }
}

/// Node's launch diagnosis looks for the sandbox wording.
pub(super) fn launch_failure(output: &str) -> String {
    let sandbox = output.contains("crbug.com/357670")
        || output.contains("No usable sandbox!")
        || output.contains("crbug.com/638180");
    if sandbox {
        return "Chromium sandboxing failed!\n\
            ================================\n\
            To avoid the sandboxing issue, do either of the following:\n  \
            - (preferred): Configure your environment to support sandboxing\n  \
            - (alternative): Launch Chromium without sandbox using 'chromiumSandbox: false' option\n\
            ================================\n"
            .to_owned();
    }
    format!("Failed to launch the browser process.\nBrowser logs:\n{output}")
}
