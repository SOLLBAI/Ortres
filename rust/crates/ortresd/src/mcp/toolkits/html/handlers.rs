//! Port of `apps/server/src/mcp/toolkits/html/handlers.ts`. A call that needs a browser installed,
//! or whose arguments this process cannot read, is Node's.

use std::sync::Arc;

use futures::FutureExt as _;
use ortres_provider::server_mcp_provider_sessions::{HtmlRenderReference, McpProviderSessions};
use ortres_shared::theme_palettes::ThemeAppearance;
use serde_json::{Map, Value, json};

use crate::html_render::bootstrap::HTML_RENDER_MAX_TITLE_LENGTH;
use crate::html_render::{
    HtmlPreview, HtmlRender, HtmlRenderError, HtmlRenderSource, PreviewError, PublishInput,
};
use crate::managed_settings::RuntimeMode;
use crate::mcp::mcp_invocation_context::{McpInvocationScope, OrchestratorMcpFailure};
use crate::mcp::mcp_tool_access::{Access, check_here};
use crate::mcp::thread_access::{ThreadAccessReads, load_caller};
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};

/// In UTF-16 units.
const MAX_HTML_LENGTH: usize = 512_000;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

pub fn handler(tool: &str) -> Option<ToolHandler> {
    Some(match tool {
        "html_preview" => |call| run(call, Tool::Preview).boxed(),
        "html_render" => |call| run(call, Tool::Render).boxed(),
        _ => return None,
    })
}

#[derive(Clone, Copy)]
enum Tool {
    Preview,
    Render,
}

async fn run(call: ToolCall, tool: Tool) -> ToolOutcome {
    // Own addresses and page files cannot be checked here on Windows.
    if cfg!(windows) {
        return ToolOutcome::ToNode;
    }
    let (Some(threads), Some(html)) = (call.host.threads(), call.host.services.html.clone()) else {
        return ToolOutcome::ToNode;
    };
    let reads = threads.runtime.threads.as_ref();
    match tool {
        Tool::Preview => preview(&call.scope, &call.arguments, reads, &html).await,
        Tool::Render => {
            let records = threads.mcp_sessions.clone();
            render(&call.scope, &call.arguments, reads, &records, &html).await
        }
    }
}

/// `Schema.Int`.
fn integer(value: &Value) -> Option<i64> {
    let number = value.as_f64()?;
    (number.fract() == 0.0 && number.abs() <= MAX_SAFE_INTEGER).then_some(number as i64)
}

/// A string of `1..=max` UTF-16 units.
fn text(value: &Value, max: usize) -> Option<&str> {
    value
        .as_str()
        .filter(|text| (1..=max).contains(&text.encode_utf16().count()))
}

/// An optional argument: `Err` for one that does not decode.
fn optional<'a, T>(
    arguments: &'a Map<String, Value>,
    name: &str,
    decode: impl Fn(&'a Value) -> Option<T>,
) -> Result<Option<T>, ()> {
    arguments
        .get(name)
        .map(|value| decode(value).ok_or(()))
        .transpose()
}

/// `html` and `path` as sent.
struct Page<'a> {
    html: Option<&'a str>,
    path: Option<&'a str>,
}

fn page(arguments: &Map<String, Value>) -> Result<Page<'_>, ()> {
    Ok(Page {
        html: optional(arguments, "html", |value| text(value, MAX_HTML_LENGTH))?,
        path: optional(arguments, "path", Value::as_str)?,
    })
}

fn takes_only(arguments: &Map<String, Value>, declared: &[&str]) -> bool {
    arguments
        .keys()
        .all(|name| declared.contains(&name.as_str()))
}

/// `pageSource`: the server reads the file for the caller, so only a thread that reads files without
/// asking may pass a path.
async fn page_source(
    page: Page<'_>,
    scope: &McpInvocationScope,
    threads: &dyn ThreadAccessReads,
) -> Result<HtmlRenderSource, OrchestratorMcpFailure> {
    let path = match page {
        Page {
            html: Some(html),
            path: None,
        } => return Ok(HtmlRenderSource::Html(html.to_owned())),
        Page {
            html: None,
            path: Some(path),
        } => path,
        _ => {
            return Err(OrchestratorMcpFailure {
                code: "invalid_request",
                message: "Pass exactly one of html or path.".to_owned(),
            });
        }
    };
    let caller = load_caller(scope, threads).await?;
    if caller.limits.runtime_mode != RuntimeMode::FullAccess {
        return Err(OrchestratorMcpFailure {
            code: "capability_denied",
            message: "Pass html instead of path: only full-access threads may pass a path."
                .to_owned(),
        });
    }
    Ok(HtmlRenderSource::Path(path.to_owned()))
}

/// `toFailure`.
fn to_failure(error: &HtmlRenderError) -> OrchestratorMcpFailure {
    OrchestratorMcpFailure {
        code: if error.is_invalid_page() {
            "invalid_request"
        } else {
            "orchestration_error"
        },
        message: error.message(),
    }
}

/// The image result of `registerImageTool`.
fn image_result(preview: HtmlPreview) -> ToolOutcome {
    let HtmlPreview {
        screenshot,
        width,
        missing_images,
    } = preview;
    let mut metadata = Map::new();
    metadata.insert("width".to_owned(), json!(width));
    metadata.insert("contentHeight".to_owned(), json!(screenshot.content_height));
    metadata.insert(
        "capturedHeight".to_owned(),
        json!(screenshot.captured_height),
    );
    metadata.insert(
        "consoleMessages".to_owned(),
        json!(screenshot.console_messages),
    );
    if !missing_images.is_empty() {
        metadata.insert("missingImages".to_owned(), json!(missing_images));
    }
    metadata.insert(
        "screenshot".to_owned(),
        json!({ "mimeType": "image/png", "width": width, "height": screenshot.captured_height }),
    );
    let structured = Value::Object(metadata);
    ToolOutcome::Content {
        content: json!([
            { "type": "text", "text": structured.to_string() },
            { "type": "image", "data": screenshot.png, "mimeType": "image/png" },
        ]),
        structured,
    }
}

/// `imageToolFailure`. Every failure of a preview reaches it as an `OrchestratorMcpFailure`.
fn image_failure(message: &str) -> ToolOutcome {
    tracing::warn!("html_preview failed");
    ToolOutcome::ContentError {
        content: json!([{ "type": "text", "text": message }]),
        structured: json!({
            "error": {
                "_tag": "OrchestratorMcpFailure",
                "operation": "preview",
                "failureCount": 1,
                "message": message,
            },
        }),
    }
}

async fn preview(
    scope: &McpInvocationScope,
    arguments: &Map<String, Value>,
    threads: &dyn ThreadAccessReads,
    html: &Arc<HtmlRender>,
) -> ToolOutcome {
    let appearance = |value: &Value| match value.as_str() {
        Some("light") => Some(ThemeAppearance::Light),
        Some("dark") => Some(ThemeAppearance::Dark),
        _ => None,
    };
    let (true, Ok(page), Ok(width), Ok(appearance)) = (
        takes_only(arguments, &["path", "html", "width", "appearance"]),
        page(arguments),
        optional(arguments, "width", integer),
        optional(arguments, "appearance", appearance),
    ) else {
        return ToolOutcome::ToNode;
    };
    if let Err(failure) = check_here(&Access::ReadsAsCaller, scope, threads).await {
        return image_failure(&failure.message);
    }
    let source = match page_source(page, scope, threads).await {
        Ok(source) => source,
        Err(failure) => return image_failure(&failure.message),
    };
    match html.preview(source, width, appearance).await {
        Ok(preview) => image_result(preview),
        Err(PreviewError::Page(error)) => image_failure(&error.message()),
        // A browser that said why it stopped may lack something on this host, which Node words.
        // A preview changes nothing, so it can run again there.
        Err(PreviewError::NoBrowser) => ToolOutcome::ToNode,
        Err(PreviewError::Browser(error)) if error.output.is_some() => ToolOutcome::ToNode,
        Err(PreviewError::Browser(error)) => image_failure(&error.message()),
    }
}

fn reference_json(reference: &HtmlRenderReference) -> Value {
    let mut value = json!({
        "attachmentId": reference.attachment_id,
        "title": reference.title,
        "height": reference.height as i64,
    });
    if let (Some(heights), Some(fields)) = (&reference.heights, value.as_object_mut()) {
        let heights: Vec<[i64; 2]> = heights
            .iter()
            .map(|(width, height)| [*width as i64, *height as i64])
            .collect();
        fields.insert("heights".to_owned(), json!(heights));
    }
    value
}

async fn render(
    scope: &McpInvocationScope,
    arguments: &Map<String, Value>,
    threads: &dyn ThreadAccessReads,
    records: &McpProviderSessions,
    html: &Arc<HtmlRender>,
) -> ToolOutcome {
    let title = arguments
        .get("title")
        .and_then(|value| text(value, HTML_RENDER_MAX_TITLE_LENGTH));
    let height = arguments.get("height").and_then(integer);
    let (true, Ok(page), Some(title), Some(height)) = (
        takes_only(arguments, &["path", "html", "title", "height"]),
        page(arguments),
        title,
        height,
    ) else {
        return ToolOutcome::ToNode;
    };
    if let Err(failure) = check_here(&Access::ActsAsCaller, scope, threads).await {
        return failure.into();
    }
    let Some(thread) = &scope.thread else {
        return ToolOutcome::ToNode;
    };
    let source = match page_source(page, scope, threads).await {
        Ok(source) => source,
        Err(failure) => return failure.into(),
    };
    let input = PublishInput {
        thread_id: &thread.thread_id,
        source,
        title,
        height,
    };
    match html.publish(input, records).await {
        Ok(reference) => ToolOutcome::Success(json!({
            "htmlRender": reference_json(&reference),
            "message": "Shown to the reader above your reply. Don't mention or describe the page; reply with only what it doesn't already say.",
        })),
        Err(error) => to_failure(&error).into(),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "handlers_tests.rs"]
mod tests;
