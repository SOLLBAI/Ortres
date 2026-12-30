//! The part of `playwright-core` the server browser uses, over the DevTools protocol: Chrome, its
//! contexts and tabs, navigation, input and page scripts. Waits, retries, selectors and error
//! texts are Playwright 1.64's; its page-side script runs unchanged from
//! `playwright_injected.js.txt`.

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use serde_json::Value;

use self::browser::Chrome;
use crate::preview::server_browser::{
    BrowserCdpSession, BrowserContexts, MakeContexts, PresentAsChrome, ServerBrowserPageOperations,
    SharedError,
};
use crate::preview::server_browser_page::Error;
use crate::server_browser_contexts::{ServerBrowserContexts, present_as_chrome};

mod browser;
mod connection;
mod downloads;
mod files;
mod frames;
mod input;
mod launch;
mod locator;
mod navigation;
mod operations;
mod page;
mod progress;
mod script;
mod snapshot;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod real_browser_tests;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

const CLOSED: &str = "Target page, context or browser has been closed";

/// Playwright's keyboard layout, the Mac's editing commands and each system's default fonts.
static TABLES: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("playwright_tables.json")).unwrap_or_default()
});

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Of a page, frame, context or request.
fn next_id() -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(10_000_000);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// `new Error(message)`.
fn js_error(message: impl Into<String>) -> Error {
    Error {
        name: "Error".to_owned(),
        message: message.into(),
    }
}

/// Playwright's client names the call in front of its message.
fn prefixed(api: &str, error: Error) -> Error {
    Error {
        message: format!("{api}: {}", error.message),
        ..error
    }
}

/// A promise: it runs to its end whether or not anyone awaits it.
fn started<T: Send + 'static>(
    work: impl Future<Output = Result<T, Error>> + Send + 'static,
) -> BoxFuture<'static, Result<T, Error>> {
    let work = tokio::spawn(work);
    async move {
        work.await
            .unwrap_or_else(|error| Err(js_error(error.to_string())))
    }
    .boxed()
}

fn shared(error: impl std::error::Error + Send + Sync + 'static) -> SharedError {
    Arc::new(error)
}

/// `new ServerBrowserContexts(options)` over installed Chromes.
pub fn make_contexts() -> MakeContexts {
    Box::new(|options| {
        Arc::new(ServerBrowserContexts::new(options, Arc::new(Chrome))) as Arc<dyn BrowserContexts>
    })
}

/// The functions of `ServerBrowserPage.ts` that drive a page of [`make_contexts`].
pub fn page_operations() -> Arc<dyn ServerBrowserPageOperations> {
    Arc::new(operations::DevToolsPageOperations)
}

/// `presentAsChrome(cdp, host)`, with Node's names for the platform and architecture.
pub fn present_pages_as_chrome(platform: String, arch: String, release: String) -> PresentAsChrome {
    Arc::new(move |cdp: Arc<dyn BrowserCdpSession>| {
        let (platform, arch, release) = (platform.clone(), arch.clone(), release.clone());
        async move {
            let send = |method: &'static str, params: Value| {
                let cdp = Arc::clone(&cdp);
                async move { cdp.send(method, params).await }
            };
            present_as_chrome(send, &platform, &arch, &release)
                .await
                .map_err(|message| shared(js_error(message)))
        }
        .boxed()
    })
}
