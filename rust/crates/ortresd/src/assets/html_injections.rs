use std::sync::LazyLock;

use regex::Regex;

// JavaScript's `\s` counts U+FEFF and not U+0085, unlike this crate's. Its `i` flag without `u`
// never folds non-ASCII into ASCII, hence `i-u` on the literals.
macro_rules! js_space {
    () => {
        r"[\t\n\x0B\x0C\r \u{a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}]"
    };
}

static THEME_PREFIX: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^\u{feff}?",
        js_space!(),
        r"*(?i-u:<!doctype)[^>]*>",
        js_space!(),
        r"*(?:(?i-u:<meta)",
        js_space!(),
        r#"+(?i-u:http-equiv="Content-Security-Policy")[^>]*>)?"#,
    ))
    .ok()
});

static CSP_PREFIX: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(?:\u{feff}?",
        js_space!(),
        r"*(?i-u:<!doctype)[^>]*>",
        js_space!(),
        r#"*)?(?:(?i-u:<meta http-equiv="Content-Security-Policy" content=")[^"]*">)?"#,
    ))
    .ok()
});

const THEME_BOOTSTRAP: &str = r##"<script>
(() => {
  try {
    const initial = new URLSearchParams(location.search).get("t3-color-scheme");
    if (initial === "light" || initial === "dark") {
      // A meta tag, unlike an inline style, survives the app's own <html style> attribute.
      const meta = document.createElement("meta");
      meta.name = "color-scheme";
      meta.content = initial;
      document.head.append(meta);
    }
  } catch {}
  window.addEventListener("message", (event) => {
    if (event.source !== window.parent) return;
    const message = event.data;
    if (!message || message.jsonrpc !== "2.0") return;
    const theme = message.method === "ui/notifications/host-context-changed"
      ? message.params?.theme
      : message.id !== undefined && message.method === undefined
        ? message.result?.hostContext?.theme
        : undefined;
    if (theme === "light" || theme === "dark") {
      document.documentElement.style.colorScheme = theme;
    }
  });
})();
</script>"##;

const COOKIE_BOOTSTRAP: &str = r##"<script>(function(){try{void document.cookie;}catch(error){if(error&&error.name==="SecurityError"){Object.defineProperty(document,"cookie",{configurable:true,get:function(){return "";},set:function(){}});}}})();</script>"##;

const DOCUMENT_BOOTSTRAP: &str = r##"<script>(function(){var host=window.parent,port=new MessageChannel(),own=port.port1;own.onmessage=function(event){var data=event.data;if(!data)return;if("alive" in data)own.postMessage({alive:data.alive});else window.dispatchEvent(new MessageEvent("message",{data:data.message,origin:data.origin,source:host}));};host.postMessage({t3:"t3-mcp-app-document"},"*",[port.port2]);})();</script>"##;

pub const FILE_PREVIEW_SCROLL_SCRIPT: &str = r##"<script>(function(){var p=window.parent,f=0;if(p===window)return;addEventListener("scroll",function(){if(!f)f=requestAnimationFrame(function(){f=0;p.postMessage({jsonrpc:"2.0",method:"t3/notifications/file-preview-scroll",params:{x:scrollX,y:scrollY}},"*");});},{passive:true});addEventListener("message",function(e){var d=e.data,q=d&&d.params;if(e.source!==p||!d||d.jsonrpc!=="2.0"||d.method!=="t3/file-preview/restore-scroll"||!q||typeof q.x!=="number"||typeof q.y!=="number")return;scrollTo({left:q.x,top:q.y,behavior:"instant"});p.postMessage({jsonrpc:"2.0",method:"t3/notifications/file-preview-scroll-restored"},"*");});})();</script>"##;

pub fn inject_mcp_app_theme_bootstrap(html: &str) -> String {
    match THEME_PREFIX.as_ref().and_then(|prefix| prefix.find(html)) {
        Some(prefix) => insert_at(html, prefix.end(), THEME_BOOTSTRAP),
        None => ["<!doctype html>", THEME_BOOTSTRAP, html].concat(),
    }
}

pub fn inject_mcp_app_cookie_bootstrap(html: &str) -> String {
    insert_after_csp(html, COOKIE_BOOTSTRAP)
}

pub fn inject_mcp_app_document_bootstrap(html: &str) -> String {
    insert_after_csp(html, DOCUMENT_BOOTSTRAP)
}

fn insert_after_csp(html: &str, script: &str) -> String {
    let at = CSP_PREFIX
        .as_ref()
        .and_then(|prefix| prefix.find(html))
        .map_or(0, |found| found.end());
    insert_at(html, at, script)
}

fn insert_at(html: &str, at: usize, script: &str) -> String {
    let (before, after) = html.split_at(at);
    [before, script, after].concat()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    const EXPECTED_THEME: &str = r##"<script>
(() => {
  try {
    const initial = new URLSearchParams(location.search).get("t3-color-scheme");
    if (initial === "light" || initial === "dark") {
      // A meta tag, unlike an inline style, survives the app's own <html style> attribute.
      const meta = document.createElement("meta");
      meta.name = "color-scheme";
      meta.content = initial;
      document.head.append(meta);
    }
  } catch {}
  window.addEventListener("message", (event) => {
    if (event.source !== window.parent) return;
    const message = event.data;
    if (!message || message.jsonrpc !== "2.0") return;
    const theme = message.method === "ui/notifications/host-context-changed"
      ? message.params?.theme
      : message.id !== undefined && message.method === undefined
        ? message.result?.hostContext?.theme
        : undefined;
    if (theme === "light" || theme === "dark") {
      document.documentElement.style.colorScheme = theme;
    }
  });
})();
</script>"##;

    const EXPECTED_COOKIE: &str = r##"<script>(function(){try{void document.cookie;}catch(error){if(error&&error.name==="SecurityError"){Object.defineProperty(document,"cookie",{configurable:true,get:function(){return "";},set:function(){}});}}})();</script>"##;

    const EXPECTED_DOCUMENT: &str = r##"<script>(function(){var host=window.parent,port=new MessageChannel(),own=port.port1;own.onmessage=function(event){var data=event.data;if(!data)return;if("alive" in data)own.postMessage({alive:data.alive});else window.dispatchEvent(new MessageEvent("message",{data:data.message,origin:data.origin,source:host}));};host.postMessage({t3:"t3-mcp-app-document"},"*",[port.port2]);})();</script>"##;

    const EXPECTED_SCROLL: &str = r##"<script>(function(){var p=window.parent,f=0;if(p===window)return;addEventListener("scroll",function(){if(!f)f=requestAnimationFrame(function(){f=0;p.postMessage({jsonrpc:"2.0",method:"t3/notifications/file-preview-scroll",params:{x:scrollX,y:scrollY}},"*");});},{passive:true});addEventListener("message",function(e){var d=e.data,q=d&&d.params;if(e.source!==p||!d||d.jsonrpc!=="2.0"||d.method!=="t3/file-preview/restore-scroll"||!q||typeof q.x!=="number"||typeof q.y!=="number")return;scrollTo({left:q.x,top:q.y,behavior:"instant"});p.postMessage({jsonrpc:"2.0",method:"t3/notifications/file-preview-scroll-restored"},"*");});})();</script>"##;

    // Recorded from the TypeScript functions: input, output before the script, output after it.
    const THEME_CASES: &[(&str, &str, &str)] = &[
        ("", "<!doctype html>", ""),
        ("<p>app</p>", "<!doctype html>", "<p>app</p>"),
        (
            "<!doctype html><html><head></head><body></body></html>",
            "<!doctype html>",
            "<html><head></head><body></body></html>",
        ),
        (
            "<!DOCTYPE HTML>\n<HTML><HEAD><SCRIPT>x()</SCRIPT></HEAD></HTML>",
            "<!DOCTYPE HTML>\n",
            "<HTML><HEAD><SCRIPT>x()</SCRIPT></HEAD></HTML>",
        ),
        (
            "<head><title>t</title></head>",
            "<!doctype html>",
            "<head><title>t</title></head>",
        ),
        (
            "<html><head><script>vendor()</script></head></html>",
            "<!doctype html>",
            "<html><head><script>vendor()</script></head></html>",
        ),
        (
            "\u{feff}<!doctype html><p>a</p>",
            "\u{feff}<!doctype html>",
            "<p>a</p>",
        ),
        ("\u{feff}<p>a</p>", "<!doctype html>", "\u{feff}<p>a</p>"),
        (
            "  \r\n\t<!DocType html>\n  <p>a</p>",
            "  \r\n\t<!DocType html>\n  ",
            "<p>a</p>",
        ),
        (
            "<!-- c --><!doctype html><p>a</p>",
            "<!doctype html>",
            "<!-- c --><!doctype html><p>a</p>",
        ),
        (
            "<!doctype html><!-- c --><p>a</p>",
            "<!doctype html>",
            "<!-- c --><p>a</p>",
        ),
        ("<!doctype html", "<!doctype html>", "<!doctype html"),
        (
            "<!doctype html>$&$1$$<p>$'</p>",
            "<!doctype html>",
            "$&$1$$<p>$'</p>",
        ),
        (
            "<!doctype html><!doctype html>",
            "<!doctype html>",
            "<!doctype html>",
        ),
        (
            "\u{a0}\u{2028}\u{3000}<!doctype html><p>a</p>",
            "\u{a0}\u{2028}\u{3000}<!doctype html>",
            "<p>a</p>",
        ),
        (
            "\u{85}<!doctype html><p>a</p>",
            "<!doctype html>",
            "\u{85}<!doctype html><p>a</p>",
        ),
        (
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>a</p>",
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\">",
            "<p>a</p>",
        ),
        (
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>a</p>",
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\">",
            "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>a</p>",
        ),
        (
            "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>a</p>",
            "<!doctype html>",
            "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>a</p>",
        ),
        (
            " <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>a</p>",
            "<!doctype html>",
            " <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>a</p>",
        ),
        (
            "<!doctype html>\n<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>a</p>",
            "<!doctype html>\n<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\">",
            "<p>a</p>",
        ),
        (
            "\u{feff}<!doctype html><META HTTP-EQUIV=\"CONTENT-SECURITY-POLICY\" CONTENT=\"DEFAULT-SRC 'NONE'\"><p>a</p>",
            "\u{feff}<!doctype html><META HTTP-EQUIV=\"CONTENT-SECURITY-POLICY\" CONTENT=\"DEFAULT-SRC 'NONE'\">",
            "<p>a</p>",
        ),
        (
            "<!doctype html><meta\n  http-equiv=\"Content-Security-Policy\" data-a=\"1\"><p>a</p>",
            "<!doctype html><meta\n  http-equiv=\"Content-Security-Policy\" data-a=\"1\">",
            "<p>a</p>",
        ),
        (
            "<!doctype html><meta http-equiv=\"Content-\u{17f}ecurity-Policy\" content=\"x\"><p>a</p>",
            "<!doctype html>",
            "<meta http-equiv=\"Content-\u{17f}ecurity-Policy\" content=\"x\"><p>a</p>",
        ),
        (
            "<!doctype html><meta http-equiv=\"refresh\" content=\"1\"><p>a</p>",
            "<!doctype html>",
            "<meta http-equiv=\"refresh\" content=\"1\"><p>a</p>",
        ),
        (
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; connect-src 'none'; frame-src blob:; object-src 'none'; base-uri 'none'; form-action 'none'\"><html><head><script>vendor()</script></head></html>",
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; connect-src 'none'; frame-src blob:; object-src 'none'; base-uri 'none'; form-action 'none'\">",
            "<html><head><script>vendor()</script></head></html>",
        ),
        (
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; connect-src https://analytics.example; frame-src blob:; object-src 'none'; base-uri 'none'; form-action 'none'\"><p>app</p>",
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; connect-src https://analytics.example; frame-src blob:; object-src 'none'; base-uri 'none'; form-action 'none'\">",
            "<p>app</p>",
        ),
    ];

    const COOKIE_CASES: &[(&str, &str, &str)] = &[
        ("", "", ""),
        ("<p>app</p>", "", "<p>app</p>"),
        (
            "<!doctype html><html><head></head><body></body></html>",
            "<!doctype html>",
            "<html><head></head><body></body></html>",
        ),
        (
            "<!DOCTYPE HTML>\n<HTML><HEAD><SCRIPT>x()</SCRIPT></HEAD></HTML>",
            "<!DOCTYPE HTML>\n",
            "<HTML><HEAD><SCRIPT>x()</SCRIPT></HEAD></HTML>",
        ),
        (
            "<head><title>t</title></head>",
            "",
            "<head><title>t</title></head>",
        ),
        (
            "<html><head><script>vendor()</script></head></html>",
            "",
            "<html><head><script>vendor()</script></head></html>",
        ),
        (
            "\u{feff}<!doctype html><p>a</p>",
            "\u{feff}<!doctype html>",
            "<p>a</p>",
        ),
        ("\u{feff}<p>a</p>", "", "\u{feff}<p>a</p>"),
        (
            "  \r\n\t<!DocType html>\n  <p>a</p>",
            "  \r\n\t<!DocType html>\n  ",
            "<p>a</p>",
        ),
        (
            "<!-- c --><!doctype html><p>a</p>",
            "",
            "<!-- c --><!doctype html><p>a</p>",
        ),
        (
            "<!doctype html><!-- c --><p>a</p>",
            "<!doctype html>",
            "<!-- c --><p>a</p>",
        ),
        ("<!doctype html", "", "<!doctype html"),
        (
            "<!doctype html>$&$1$$<p>$'</p>",
            "<!doctype html>",
            "$&$1$$<p>$'</p>",
        ),
        (
            "<!doctype html><!doctype html>",
            "<!doctype html>",
            "<!doctype html>",
        ),
        (
            "\u{a0}\u{2028}\u{3000}<!doctype html><p>a</p>",
            "\u{a0}\u{2028}\u{3000}<!doctype html>",
            "<p>a</p>",
        ),
        (
            "\u{85}<!doctype html><p>a</p>",
            "",
            "\u{85}<!doctype html><p>a</p>",
        ),
        (
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>a</p>",
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\">",
            "<p>a</p>",
        ),
        (
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>a</p>",
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\">",
            "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>a</p>",
        ),
        (
            "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>a</p>",
            "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\">",
            "<p>a</p>",
        ),
        (
            " <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>a</p>",
            "",
            " <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>a</p>",
        ),
        (
            "<!doctype html>\n<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>a</p>",
            "<!doctype html>\n<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\">",
            "<p>a</p>",
        ),
        (
            "\u{feff}<!doctype html><META HTTP-EQUIV=\"CONTENT-SECURITY-POLICY\" CONTENT=\"DEFAULT-SRC 'NONE'\"><p>a</p>",
            "\u{feff}<!doctype html><META HTTP-EQUIV=\"CONTENT-SECURITY-POLICY\" CONTENT=\"DEFAULT-SRC 'NONE'\">",
            "<p>a</p>",
        ),
        (
            "<!doctype html><meta\n  http-equiv=\"Content-Security-Policy\" data-a=\"1\"><p>a</p>",
            "<!doctype html>",
            "<meta\n  http-equiv=\"Content-Security-Policy\" data-a=\"1\"><p>a</p>",
        ),
        (
            "<!doctype html><meta http-equiv=\"Content-\u{17f}ecurity-Policy\" content=\"x\"><p>a</p>",
            "<!doctype html>",
            "<meta http-equiv=\"Content-\u{17f}ecurity-Policy\" content=\"x\"><p>a</p>",
        ),
        (
            "<!doctype html><meta http-equiv=\"refresh\" content=\"1\"><p>a</p>",
            "<!doctype html>",
            "<meta http-equiv=\"refresh\" content=\"1\"><p>a</p>",
        ),
        (
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; connect-src 'none'; frame-src blob:; object-src 'none'; base-uri 'none'; form-action 'none'\"><html><head><script>vendor()</script></head></html>",
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; connect-src 'none'; frame-src blob:; object-src 'none'; base-uri 'none'; form-action 'none'\">",
            "<html><head><script>vendor()</script></head></html>",
        ),
        (
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; connect-src https://analytics.example; frame-src blob:; object-src 'none'; base-uri 'none'; form-action 'none'\"><p>app</p>",
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; connect-src https://analytics.example; frame-src blob:; object-src 'none'; base-uri 'none'; form-action 'none'\">",
            "<p>app</p>",
        ),
    ];

    const DOCUMENT_CASES: &[(&str, &str, &str)] = &[
        ("", "", ""),
        ("<p>app</p>", "", "<p>app</p>"),
        (
            "<!doctype html><html><head></head><body></body></html>",
            "<!doctype html>",
            "<html><head></head><body></body></html>",
        ),
        (
            "<!DOCTYPE HTML>\n<HTML><HEAD><SCRIPT>x()</SCRIPT></HEAD></HTML>",
            "<!DOCTYPE HTML>\n",
            "<HTML><HEAD><SCRIPT>x()</SCRIPT></HEAD></HTML>",
        ),
        (
            "<head><title>t</title></head>",
            "",
            "<head><title>t</title></head>",
        ),
        (
            "<html><head><script>vendor()</script></head></html>",
            "",
            "<html><head><script>vendor()</script></head></html>",
        ),
        (
            "\u{feff}<!doctype html><p>a</p>",
            "\u{feff}<!doctype html>",
            "<p>a</p>",
        ),
        ("\u{feff}<p>a</p>", "", "\u{feff}<p>a</p>"),
        (
            "  \r\n\t<!DocType html>\n  <p>a</p>",
            "  \r\n\t<!DocType html>\n  ",
            "<p>a</p>",
        ),
        (
            "<!-- c --><!doctype html><p>a</p>",
            "",
            "<!-- c --><!doctype html><p>a</p>",
        ),
        (
            "<!doctype html><!-- c --><p>a</p>",
            "<!doctype html>",
            "<!-- c --><p>a</p>",
        ),
        ("<!doctype html", "", "<!doctype html"),
        (
            "<!doctype html>$&$1$$<p>$'</p>",
            "<!doctype html>",
            "$&$1$$<p>$'</p>",
        ),
        (
            "<!doctype html><!doctype html>",
            "<!doctype html>",
            "<!doctype html>",
        ),
        (
            "\u{a0}\u{2028}\u{3000}<!doctype html><p>a</p>",
            "\u{a0}\u{2028}\u{3000}<!doctype html>",
            "<p>a</p>",
        ),
        (
            "\u{85}<!doctype html><p>a</p>",
            "",
            "\u{85}<!doctype html><p>a</p>",
        ),
        (
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>a</p>",
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\">",
            "<p>a</p>",
        ),
        (
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>a</p>",
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\">",
            "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>a</p>",
        ),
        (
            "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>a</p>",
            "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\">",
            "<p>a</p>",
        ),
        (
            " <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>a</p>",
            "",
            " <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>a</p>",
        ),
        (
            "<!doctype html>\n<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><p>a</p>",
            "<!doctype html>\n<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\">",
            "<p>a</p>",
        ),
        (
            "\u{feff}<!doctype html><META HTTP-EQUIV=\"CONTENT-SECURITY-POLICY\" CONTENT=\"DEFAULT-SRC 'NONE'\"><p>a</p>",
            "\u{feff}<!doctype html><META HTTP-EQUIV=\"CONTENT-SECURITY-POLICY\" CONTENT=\"DEFAULT-SRC 'NONE'\">",
            "<p>a</p>",
        ),
        (
            "<!doctype html><meta\n  http-equiv=\"Content-Security-Policy\" data-a=\"1\"><p>a</p>",
            "<!doctype html>",
            "<meta\n  http-equiv=\"Content-Security-Policy\" data-a=\"1\"><p>a</p>",
        ),
        (
            "<!doctype html><meta http-equiv=\"Content-\u{17f}ecurity-Policy\" content=\"x\"><p>a</p>",
            "<!doctype html>",
            "<meta http-equiv=\"Content-\u{17f}ecurity-Policy\" content=\"x\"><p>a</p>",
        ),
        (
            "<!doctype html><meta http-equiv=\"refresh\" content=\"1\"><p>a</p>",
            "<!doctype html>",
            "<meta http-equiv=\"refresh\" content=\"1\"><p>a</p>",
        ),
        (
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; connect-src 'none'; frame-src blob:; object-src 'none'; base-uri 'none'; form-action 'none'\"><html><head><script>vendor()</script></head></html>",
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; connect-src 'none'; frame-src blob:; object-src 'none'; base-uri 'none'; form-action 'none'\">",
            "<html><head><script>vendor()</script></head></html>",
        ),
        (
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; connect-src https://analytics.example; frame-src blob:; object-src 'none'; base-uri 'none'; form-action 'none'\"><p>app</p>",
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; connect-src https://analytics.example; frame-src blob:; object-src 'none'; base-uri 'none'; form-action 'none'\">",
            "<p>app</p>",
        ),
    ];

    fn check(inject: fn(&str) -> String, script: &str, cases: &[(&str, &str, &str)]) {
        for (input, before, after) in cases {
            assert_eq!(inject(input), [before, script, after].concat(), "{input:?}");
        }
    }

    #[test]
    fn inject_mcp_app_theme_bootstrap_matches_type_script() {
        check(inject_mcp_app_theme_bootstrap, EXPECTED_THEME, THEME_CASES);
    }

    #[test]
    fn inject_mcp_app_cookie_bootstrap_matches_type_script() {
        check(
            inject_mcp_app_cookie_bootstrap,
            EXPECTED_COOKIE,
            COOKIE_CASES,
        );
    }

    #[test]
    fn inject_mcp_app_document_bootstrap_matches_type_script() {
        check(
            inject_mcp_app_document_bootstrap,
            EXPECTED_DOCUMENT,
            DOCUMENT_CASES,
        );
    }

    #[test]
    fn file_preview_scroll_script_matches_type_script() {
        assert_eq!(FILE_PREVIEW_SCROLL_SCRIPT, EXPECTED_SCROLL);
    }

    #[test]
    fn keeps_stored_csp_before_each_bootstrap_and_vendor_scripts_after_it() {
        let snapshot = "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; connect-src 'none'; frame-src blob:; object-src 'none'; base-uri 'none'; form-action 'none'\"><html><head><script>vendor()</script></head></html>";
        for inject in [
            inject_mcp_app_theme_bootstrap,
            inject_mcp_app_cookie_bootstrap,
            inject_mcp_app_document_bootstrap,
        ] {
            let html = inject(snapshot);
            let script = html.find("<script>").expect("bootstrap");
            assert!(html.find("Content-Security-Policy").expect("policy") < script);
            assert!(script < html.find("vendor()").expect("vendor"));
            assert!(html.ends_with(&snapshot[snapshot.find("<html>").expect("document")..]));
        }
    }
}
