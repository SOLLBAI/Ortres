//! Port of `apps/server/src/htmlRender/HtmlRender.ts`. The browser is an input,
//! [`HeadlessChrome`], so that tests run none.
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_fs::metadata::{ServerDirs, is_server_internal_path};
use ortres_provider::server_mcp_provider_sessions::{
    HtmlRenderReference, McpProviderSessions, PageInput,
};
use ortres_shared::js_text::js_trim;
use ortres_shared::theme_palettes::{
    T3_CODE_DARK_THEME_COLORS, T3_CODE_LIGHT_THEME_COLORS, ThemeAppearance,
};
use tokio::sync::Semaphore;

use self::bootstrap::{
    HTML_RENDER_COLUMN_WIDTH, HTML_RENDER_MAX_TITLE_LENGTH, HTML_RENDER_MEASURE_FONTS,
    HTML_RENDER_MEASURE_WIDTHS, clamp_html_render_height, html_render_theme,
    html_render_theme_fragment, inject_html_render_bootstrap,
};
use self::headless_chrome::{
    CaptureHtmlScreenshotInput, HtmlRenderBrowserError, HtmlScreenshot, MeasureHtmlHeightsInput,
    PublicProxy,
};
use self::own_browser::{LaunchFailure, OwnBrowser, said_by_chrome};
use self::public_proxy::{ProxyHost, public_proxy};
use crate::mcp_apps::mcp_app_snapshot::create_attachment_id;
use crate::preview::preview_browser::PreviewBrowserError;
use crate::preview::preview_browser_host::PreviewBrowserHostError;

pub mod bootstrap;
pub mod headless_chrome;
pub mod own_browser;
pub mod page;
pub mod public_proxy;

const MIB: u64 = 1024 * 1024;
pub(crate) const MAX_IMAGE_BYTES: u64 = 10 * MIB;
pub(crate) const MAX_PAGE_BYTES: u64 = 25 * MIB;

/// `formatMib`: `toFixed(1)` of the exact value.
fn format_mib(bytes: u64) -> String {
    let tenths = (u128::from(bytes) * 10 + u128::from(MIB) / 2) / u128::from(MIB);
    format!("{}.{} MiB", tenths / 10, tenths % 10)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HtmlRenderError {
    File { path: String },
    FileTooLarge { path: String, size_bytes: u64 },
    ImagesNotFound { paths: Vec<String> },
    ImageTooLarge { path: String, size_bytes: u64 },
    PageTooLarge { size_bytes: u64 },
    ViewportHeight { found: String },
    Store,
}

impl HtmlRenderError {
    pub fn message(&self) -> String {
        match self {
            Self::File { path } => format!(
                "{path} is not a readable HTML document. Pass an absolute path to a regular .html file that starts with <!doctype html> or <html>, or pass html instead."
            ),
            Self::FileTooLarge { path, size_bytes } => format!(
                "{path} is {}; a page must be at most {}.",
                format_mib(*size_bytes),
                format_mib(MAX_PAGE_BYTES)
            ),
            Self::ImagesNotFound { paths } => format!(
                "These local images could not be read: {}. Use absolute paths to existing image files, or remove them.",
                paths.join(", ")
            ),
            Self::ImageTooLarge { path, size_bytes } => format!(
                "{path} is {}; each local image must be at most {}.",
                format_mib(*size_bytes),
                format_mib(MAX_IMAGE_BYTES)
            ),
            Self::PageTooLarge { size_bytes } => format!(
                "With its images inlined the page is {}; the limit is {}. Use smaller images.",
                format_mib(*size_bytes),
                format_mib(MAX_PAGE_BYTES)
            ),
            Self::ViewportHeight { found } => format!(
                "The page uses a viewport height unit ({found}). The frame grows to fit the page, so a size that follows the viewport makes it grow again and again. Let content set the height, or use fixed pixel heights."
            ),
            Self::Store => "The HTML render could not be saved.".to_owned(),
        }
    }

    /// Whether the handler reports `invalid_request`: `INVALID_PAGE_ERRORS`.
    pub fn is_invalid_page(&self) -> bool {
        !matches!(self, Self::Store)
    }
}

const MIN_PREVIEW_WIDTH: i64 = 240;
const MAX_PREVIEW_WIDTH: i64 = 1_600;
const MAX_CONCURRENT_BROWSERS: usize = 2;
const MEASURE_TIMEOUT: Duration = Duration::from_secs(6);

/// The exports of `headlessChrome.ts`.
pub trait HeadlessChrome: Send + Sync + 'static {
    fn capture_html_screenshot(
        &self,
        input: CaptureHtmlScreenshotInput,
    ) -> BoxFuture<'static, Result<HtmlScreenshot, HtmlRenderBrowserError>>;

    /// `(width, height)` per width.
    fn measure_html_heights(
        &self,
        input: MeasureHtmlHeightsInput,
    ) -> BoxFuture<'static, Result<Vec<(u32, u64)>, HtmlRenderBrowserError>>;
}

/// [`headless_chrome`] itself.
pub struct Chrome;

impl HeadlessChrome for Chrome {
    fn capture_html_screenshot(
        &self,
        input: CaptureHtmlScreenshotInput,
    ) -> BoxFuture<'static, Result<HtmlScreenshot, HtmlRenderBrowserError>> {
        headless_chrome::capture_html_screenshot(input).boxed()
    }

    fn measure_html_heights(
        &self,
        input: MeasureHtmlHeightsInput,
    ) -> BoxFuture<'static, Result<Vec<(u32, u64)>, HtmlRenderBrowserError>> {
        headless_chrome::measure_html_heights(input).boxed()
    }
}

/// `PreviewBrowser.installed`.
pub type InstalledBrowser = Arc<dyn Fn() -> BoxFuture<'static, Option<String>> + Send + Sync>;

/// `HtmlRenderSource`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HtmlRenderSource {
    Html(String),
    Path(String),
}

pub struct HtmlRenderInput {
    pub attachments_dir: PathBuf,
    pub server_dirs: ServerDirs,
    /// `sandboxDisabled` of the environment.
    pub no_sandbox: bool,
    pub installed: InstalledBrowser,
    /// Only of a server without Node: beside it Node installs, so the tools folder has one writer.
    pub own_browser: Option<OwnBrowser>,
    pub chrome: Arc<dyn HeadlessChrome>,
    pub proxy_host: Arc<dyn ProxyHost>,
}

pub struct PublishInput<'a> {
    pub thread_id: &'a str,
    pub source: HtmlRenderSource,
    pub title: &'a str,
    pub height: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlPreview {
    pub screenshot: HtmlScreenshot,
    pub width: u32,
    pub missing_images: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewError {
    Page(HtmlRenderError),
    Browser(HtmlRenderBrowserError),
    Install(PreviewBrowserError),
    Host(PreviewBrowserHostError),
    /// The browser stopped, and `said` why.
    Stopped {
        error: HtmlRenderBrowserError,
        said: String,
    },
    /// Node goes on: it installs a browser that is missing, and words what the host lacks when one
    /// said why it stopped. A preview changes nothing, so it can run again there.
    ForNode,
}

impl From<HtmlRenderError> for PreviewError {
    fn from(error: HtmlRenderError) -> Self {
        Self::Page(error)
    }
}

/// A published page that nothing has recorded yet: dropping it leaves neither the attachment nor a
/// recoverable reference.
struct Unpublished {
    file: PathBuf,
    records: McpProviderSessions,
    thread_id: String,
    reference: HtmlRenderReference,
    kept: bool,
}

impl Drop for Unpublished {
    fn drop(&mut self) {
        if !self.kept {
            let _ = std::fs::remove_file(&self.file);
            self.records.take_html_render(
                &self.thread_id,
                &PageInput::default(),
                Some(&self.reference),
            );
        }
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, HtmlRenderError> + Send + 'static,
) -> Result<T, HtmlRenderError> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or(Err(HtmlRenderError::Store))
}

/// The bootstrap goes in first so its head scan never runs over inlined image data.
fn inline(html: &str) -> Result<page::Inlined, HtmlRenderError> {
    let html = inject_html_render_bootstrap(html).ok_or(HtmlRenderError::Store)?;
    page::inline_local_images(&html)
}

fn render_title(title: &str) -> String {
    let units: Vec<u16> = js_trim(title)
        .encode_utf16()
        .take(HTML_RENDER_MAX_TITLE_LENGTH)
        .collect();
    if units.is_empty() {
        "HTML".to_owned()
    } else {
        String::from_utf16_lossy(&units)
    }
}

/// `HtmlRender`.
pub struct HtmlRender {
    input: HtmlRenderInput,
    browsers: Arc<Semaphore>,
}

impl HtmlRender {
    pub fn new(input: HtmlRenderInput) -> Self {
        Self {
            input,
            browsers: Arc::new(Semaphore::new(MAX_CONCURRENT_BROWSERS)),
        }
    }

    async fn read_source(&self, source: &HtmlRenderSource) -> Result<String, HtmlRenderError> {
        match source {
            HtmlRenderSource::Html(html) => Ok(html.clone()),
            HtmlRenderSource::Path(path) => {
                let dirs = self.input.server_dirs.clone();
                page::read_page_file(path, move |file| is_server_internal_path(file, &dirs)).await
            }
        }
    }

    pub async fn prepare(&self, html: String) -> Result<String, HtmlRenderError> {
        blocking(move || {
            page::reject_viewport_height(&html)?;
            let inlined = inline(&html)?;
            if inlined.missing.is_empty() {
                Ok(inlined.html)
            } else {
                Err(HtmlRenderError::ImagesNotFound {
                    paths: inlined.missing,
                })
            }
        })
        .await
    }

    /// One of the two browser permits and a proxy of its own, both held until the browser ended.
    async fn proxy(&self) -> Result<PublicProxy, HtmlRenderBrowserError> {
        let permit = Arc::clone(&self.browsers).acquire_owned().await.ok();
        let proxy = public_proxy(Arc::clone(&self.input.proxy_host))
            .await
            .map_err(|error| HtmlRenderBrowserError {
                cause: Some(error.to_string()),
                ..HtmlRenderBrowserError::new("the preview proxy could not start")
            })?;
        Ok(PublicProxy {
            port: proxy.port,
            fake_ip_hosts: Arc::clone(&proxy.fake_ip_hosts),
            server: Box::new((proxy, permit)),
        })
    }

    /// `None` when there is nothing to measure with, or it failed.
    async fn measure(&self, html: String) -> Option<Vec<(u32, u64)>> {
        let executable = (self.input.installed)().await?;
        let theme = html_render_theme(
            &T3_CODE_DARK_THEME_COLORS,
            ThemeAppearance::Dark,
            HTML_RENDER_MEASURE_FONTS,
        );
        let url_fragment = html_render_theme_fragment(&theme);
        let measured = tokio::time::timeout(MEASURE_TIMEOUT, async {
            let input = MeasureHtmlHeightsInput {
                executable: executable.into(),
                no_sandbox: self.input.no_sandbox,
                html,
                widths: HTML_RENDER_MEASURE_WIDTHS.to_vec(),
                url_fragment,
                proxy: self.proxy().await?,
            };
            self.input.chrome.measure_html_heights(input).await
        })
        .await
        .unwrap_or_else(|_| {
            Err(HtmlRenderBrowserError::new(
                "measuring took longer than 6 seconds",
            ))
        });
        match measured {
            Ok(mut heights) => {
                heights.sort_by_key(|(width, _)| *width);
                Some(heights)
            }
            Err(error) => {
                tracing::warn!(
                    reason = error.reason,
                    "Could not measure an HTML render; publishing it without heights."
                );
                None
            }
        }
    }

    pub async fn publish(
        &self,
        input: PublishInput<'_>,
        records: &McpProviderSessions,
    ) -> Result<HtmlRenderReference, HtmlRenderError> {
        let source = self.read_source(&input.source).await?;
        let html = self.prepare(source.clone()).await?;
        // The `-html` id suffix makes the asset route serve it as a sandboxed text/html document.
        let attachment_id =
            create_attachment_id(input.thread_id, Some("html")).ok_or(HtmlRenderError::Store)?;
        let mut reference = HtmlRenderReference {
            attachment_id: attachment_id.clone(),
            title: render_title(input.title),
            height: clamp_html_render_height(input.height as f64) as f64,
            heights: None,
        };
        let unpublished = Unpublished {
            file: self
                .input
                .attachments_dir
                .join(format!("{attachment_id}.html")),
            records: records.clone(),
            thread_id: input.thread_id.to_owned(),
            reference: reference.clone(),
            kept: false,
        };
        // The guard goes with the write, which goes on when the caller goes away.
        let (html, mut unpublished) = blocking(move || {
            std::fs::write(&unpublished.file, &html).map_err(|_| HtmlRenderError::Store)?;
            Ok((html, unpublished))
        })
        .await?;
        reference.heights = self.measure(html).await.map(|heights| {
            heights
                .into_iter()
                .map(|(width, height)| (f64::from(width), height as f64))
                .collect()
        });
        records.record_html_render(
            input.thread_id,
            &source,
            match &input.source {
                HtmlRenderSource::Path(path) => Some(path),
                HtmlRenderSource::Html(_) => None,
            },
            input.title,
            input.height as f64,
            reference.clone(),
        );
        unpublished.kept = true;
        Ok(reference)
    }

    /// `launching`'s `catchTags`.
    async fn launch_failure(
        &self,
        executable: String,
        error: HtmlRenderBrowserError,
    ) -> PreviewError {
        let Some(output) = error.output.clone() else {
            return PreviewError::Browser(error);
        };
        let Some(own) = &self.input.own_browser else {
            return PreviewError::ForNode;
        };
        let said = said_by_chrome(&output);
        let failure = LaunchFailure { executable, output };
        match ((own.diagnose)(failure).await, said) {
            (Some(of_host), _) => PreviewError::Host(of_host),
            (None, Some(said)) => PreviewError::Stopped { error, said },
            (None, None) => PreviewError::Browser(error),
        }
    }

    // One preview at a time, so the size of its error does not matter.
    #[allow(clippy::result_large_err)]
    pub async fn preview(
        &self,
        source: HtmlRenderSource,
        width: Option<i64>,
        appearance: Option<ThemeAppearance>,
    ) -> Result<HtmlPreview, PreviewError> {
        let width = width
            .unwrap_or(HTML_RENDER_COLUMN_WIDTH)
            .clamp(MIN_PREVIEW_WIDTH, MAX_PREVIEW_WIDTH) as u32;
        let appearance = appearance.unwrap_or(ThemeAppearance::Dark);
        let source = self.read_source(&source).await?;
        let inlined = blocking(move || {
            page::reject_viewport_height(&source)?;
            inline(&source)
        })
        .await?;
        let executable = match &self.input.own_browser {
            Some(own) => (own.executable)().await.map_err(PreviewError::Install)?,
            None => (self.input.installed)()
                .await
                .ok_or(PreviewError::ForNode)?,
        };
        let colors = match appearance {
            ThemeAppearance::Light => &T3_CODE_LIGHT_THEME_COLORS,
            ThemeAppearance::Dark => &T3_CODE_DARK_THEME_COLORS,
        };
        let theme = html_render_theme(colors, appearance, HTML_RENDER_MEASURE_FONTS);
        let input = CaptureHtmlScreenshotInput {
            executable: executable.clone().into(),
            no_sandbox: self.input.no_sandbox,
            html: inlined.html,
            width,
            url_fragment: html_render_theme_fragment(&theme),
            appearance,
            proxy: self.proxy().await.map_err(PreviewError::Browser)?,
        };
        let screenshot = match self.input.chrome.capture_html_screenshot(input).await {
            Ok(screenshot) => screenshot,
            Err(error) => return Err(self.launch_failure(executable, error).await),
        };
        Ok(HtmlPreview {
            screenshot,
            width,
            missing_images: inlined.missing,
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
pub(crate) mod tests;

#[cfg(all(test, unix))]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "real_browser_tests.rs"]
mod real_browser_tests;
