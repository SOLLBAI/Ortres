//! `ServerBrowser.layer` of a server without Node: the one browser of this process.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::FutureExt as _;
use ortres_shared::host_process;

use super::desktop_browser_channel;
use super::devtools_browser::{make_contexts, page_operations, present_pages_as_chrome};
use super::preview_browser::PreviewBrowser;
use super::preview_browser_host::sandbox_blocked;
use super::server_browser::{
    LaunchFailure, ServerBrowser, ServerBrowserInputs, SharedDesktopChannel, SharedError,
    SystemClock, viewer_state,
};
use super::{profiles_rpc, sessions_rpc};
use crate::environment::server_environment::make_identity;
use crate::html_render::own_browser::{self, OwnBrowser, this_process};
use crate::mcp::preview_automation_broker;
use crate::preview_agent_activity;
use crate::process::agent_scope;

struct Running {
    state_dir: PathBuf,
    browser: Arc<ServerBrowser>,
}

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);

fn running_here() -> MutexGuard<'static, Option<Running>> {
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `None` when Node has the browser.
pub fn running() -> Option<Arc<ServerBrowser>> {
    let running = running_here();
    running.as_ref().map(|running| Arc::clone(&running.browser))
}

/// The browser that keeps its profiles in `state_dir`.
pub fn running_in(state_dir: &Path) -> Option<Arc<ServerBrowser>> {
    let running = running_here();
    let running = running.as_ref()?;
    (running.state_dir == state_dir).then(|| Arc::clone(&running.browser))
}

/// Offers the browser to clients and agents. Chrome itself starts with the first tab.
pub async fn start(state_dir: &Path, installed: PreviewBrowser) {
    if running_here().is_some() {
        return;
    }
    let Some(manager) = sessions_rpc::manager() else {
        tracing::error!("the preview sessions have no holder, so no browser tabs open here");
        return;
    };
    let id_path = state_dir.join("environment-id");
    let Ok(identity) = make_identity(state_dir, &id_path) else {
        tracing::error!("the id of this environment cannot be read, so no browser tabs open here");
        return;
    };
    let base_dir = state_dir.parent().unwrap_or(state_dir);
    let base_dir = base_dir.to_string_lossy().into_owned();
    let OwnBrowser {
        executable,
        diagnose,
    } = OwnBrowser::new(installed, base_dir.clone());
    let platform = host_process::platform();
    let desktop_channel = desktop_browser_channel::layer(None, None);
    let browser = viewer_state::make(ServerBrowserInputs {
        base_dir,
        state_dir: state_dir.to_owned(),
        attachments_dir: state_dir.join("attachments"),
        environment_id: identity.get_environment_id().to_owned(),
        host: this_process(),
        sandbox_blocked: sandbox_blocked(platform).await,
        manager: Arc::new(manager),
        broker: preview_automation_broker::rpc::broker(),
        // The desktop app draws no tabs over a server without Node.
        desktop_channel: Arc::new(SharedDesktopChannel(Arc::new(desktop_channel))),
        agent_turns: preview_agent_activity::shared().changes(),
        agent_scope: agent_scope::layer(&state_dir.to_string_lossy()),
        executable: Arc::new(move || {
            executable()
                .map(|found| found.map_err(|error| Arc::new(error) as SharedError))
                .boxed()
        }),
        diagnose: Arc::new(
            move |LaunchFailure {
                      executable, output, ..
                  }| diagnose(own_browser::LaunchFailure { executable, output }),
        ),
        profiles: profiles_rpc::held(),
        contexts: make_contexts(),
        present_as_chrome: present_pages_as_chrome(
            platform.to_owned(),
            host_process::architecture().to_owned(),
            host_process::kernel_release(),
        ),
        page_operations: page_operations(),
        clock: Arc::new(SystemClock::new()),
    })
    .await;
    *running_here() = Some(Running {
        state_dir: state_dir.to_owned(),
        browser: Arc::new(browser),
    });
}

/// Ends Chrome and waits for it.
pub async fn close() {
    let running = running_here().take();
    if let Some(running) = running {
        running.browser.close().await;
    }
}
