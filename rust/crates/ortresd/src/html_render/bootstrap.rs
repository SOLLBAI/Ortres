//! The part of `packages/shared/src/htmlRender.ts` that prepares a page: the theme, the base sheet
//! and the bootstrap. The two strings are what TypeScript writes, byte for byte.

use std::sync::LazyLock;

use ortres_shared::js_text::is_js_space;
use ortres_shared::theme_palettes::{
    T3_CODE_DARK_THEME_COLORS, T3_CODE_LIGHT_THEME_COLORS, ThemeAppearance, ThemeColors,
};
use regex::Regex;
use serde_json::{Map, Value, json};

pub const HTML_RENDER_MIN_HEIGHT: f64 = 80.0;
pub const HTML_RENDER_MAX_HEIGHT: f64 = 2000.0;
pub const HTML_RENDER_MAX_TITLE_LENGTH: usize = 200;
pub const HTML_RENDER_MEASURE_WIDTHS: [u32; 9] = [320, 375, 430, 520, 640, 728, 860, 1000, 1144];
pub const HTML_RENDER_COLUMN_WIDTH: i64 = 728;

const fn appearance_name(appearance: ThemeAppearance) -> &'static str {
    match appearance {
        ThemeAppearance::Light => "light",
        ThemeAppearance::Dark => "dark",
    }
}

#[derive(Debug, Clone, Copy)]
pub struct HtmlRenderFonts {
    pub sans: &'static str,
    pub mono: &'static str,
}

pub const HTML_RENDER_DEFAULT_FONTS: HtmlRenderFonts = HtmlRenderFonts {
    sans: r#"-apple-system, BlinkMacSystemFont, "Segoe UI", system-ui, sans-serif"#,
    mono: r#""SF Mono", "SFMono-Regular", Menlo, Consolas, "Liberation Mono", monospace"#,
};

pub const HTML_RENDER_MEASURE_FONTS: HtmlRenderFonts = HtmlRenderFonts {
    sans: r#""Liberation Sans", Arimo, Arial, Helvetica, sans-serif"#,
    mono: r#""Liberation Mono", Cousine, Menlo, Consolas, monospace"#,
};

const BASE_CSS: &str = r##"html{box-sizing:border-box;padding:8px;background:var(--background);color:var(--foreground);font-family:var(--font-sans);font-size:14px;line-height:1.5;-webkit-font-smoothing:antialiased;-webkit-text-size-adjust:100%;scrollbar-width:none}html::-webkit-scrollbar{display:none}body{margin:0}code,kbd,pre,samp{font-family:var(--font-mono)}:where(:focus-visible){outline:2px solid var(--ring)}:focus-visible{outline-width:2px!important;outline-offset:-2px!important}:where(img:not(a[href] img,button img)){cursor:zoom-in}"##;

const BOOTSTRAP_SCRIPT: &str = r##"(function(){var s=document.getElementById("t3-theme"),n=0,P=/[#&]t3-contain-scroll(?:&|$)/.test(location.hash);if(!s)return;var b="html{box-sizing:border-box;padding:8px;background:var(--background);color:var(--foreground);font-family:var(--font-sans);font-size:14px;line-height:1.5;-webkit-font-smoothing:antialiased;-webkit-text-size-adjust:100%;scrollbar-width:none}html::-webkit-scrollbar{display:none}body{margin:0}code,kbd,pre,samp{font-family:var(--font-mono)}:where(:focus-visible){outline:2px solid var(--ring)}:focus-visible{outline-width:2px!important;outline-offset:-2px!important}:where(img:not(a[href] img,button img)){cursor:zoom-in}";function a(t){if(!t||typeof t!=="object"||!t.variables||typeof t.variables!=="object")return;var c=":root{color-scheme:"+(t.appearance==="light"?"light":"dark")+";";for(var k in t.variables){if(/^--[a-z0-9-]+$/.test(k))c+=k+":"+String(t.variables[k]).replace(/[;{}<>]/g,"")+";";}s.textContent=c+"}"+b;}try{var m=/[#&]t3-theme=([^&]*)/.exec(location.hash);if(m){a(JSON.parse(decodeURIComponent(m[1])));history.replaceState(history.state,"",location.pathname+location.search);}}catch(e){}window.addEventListener("message",function(e){var d=e.data,p=d&&d.params;if(d&&d.jsonrpc==="2.0"&&d.method==="ui/notifications/host-context-changed"&&p&&p.styles)a({appearance:p.theme,variables:p.styles.variables});});document.addEventListener("click",function(e){var l=e.isTrusted?e.composedPath().find(function(t){return t&&t.matches&&t.matches("a[href]");}):null,u;if(!l)return;try{u=new URL(l.getAttribute("href"),document.baseURI);}catch(x){return;}if(!/^https?:$/.test(u.protocol)||u.href.split("#")[0]===location.href.split("#")[0])return;if(window.parent!==window){e.preventDefault();window.parent.postMessage({jsonrpc:"2.0",id:"t3-link-"+(++n),method:"ui/open-link",params:{url:u.href,metaKey:e.metaKey,ctrlKey:e.ctrlKey}},"*");}else{l.setAttribute("target","_blank");l.setAttribute("rel","noopener");}},true);document.addEventListener("click",function(e){var t=e.composedPath()[0],l=t&&t.closest?t.closest("label,a[href],button,input,select,textarea"):null,c=l&&l.tagName==="LABEL"?l.control:null;if(e.isTrusted&&c&&document.activeElement!==c)c.focus({preventScroll:true});},true);if(window.parent!==window){if(P){Element.prototype.scrollIntoView=function(v){var o=v!==null&&(typeof v==="object"||typeof v==="function")?v:{block:v===undefined||v===null||v?"start":"end"},B=o.block||"start",I=o.inline||"nearest",H=o.behavior||"auto",m=function(z){return parseFloat(z)||0;},g=getComputedStyle(this),r=this.getBoundingClientRect(),t=r.top-m(g.scrollMarginTop),b=r.bottom+m(g.scrollMarginBottom),l=r.left-m(g.scrollMarginLeft),R=r.right+m(g.scrollMarginRight),x=0,y=0,e=this,f=g.position==="fixed",d=function(a,z,lo,hi,k){var L=z-a>hi-lo;return k==="start"?a-lo:k==="end"?z-hi:k==="center"?(a+z-lo-hi)/2:a<lo&&z>hi?0:a<lo?L?z-hi:a-lo:z>hi?L?a-lo:z-hi:0;},w=function(top,left,c,s,go){var p=function(n){return m(s["scrollPadding"+n]);},n=s.direction==="rtl"?c.clientWidth-c.scrollWidth:0,dy=d(t-y,b-y,top+p("Top"),top+c.clientHeight-p("Bottom"),B),dx=d(l-x,R-x,left+p("Left"),left+c.clientWidth-p("Right"),I);dy=Math.max(-c.scrollTop,Math.min(c.scrollHeight-c.clientHeight-c.scrollTop,dy));dx=Math.max(n-c.scrollLeft,Math.min(n+c.scrollWidth-c.clientWidth-c.scrollLeft,dx));if(dx||dy)go({left:dx,top:dy,behavior:H});x+=dx;y+=dy;},u=document.scrollingElement||document.documentElement;while(!f){e=e.parentElement||(e.getRootNode&&e.getRootNode().host);if(!e)break;if(e===u||e===document.documentElement)continue;var h=getComputedStyle(document.documentElement),s=getComputedStyle(e),c=e.getBoundingClientRect();if(e===document.body&&h.overflowX+h.overflowY==="visiblevisible")continue;if(/auto|scroll|hidden/.test(s.overflowX+s.overflowY))w(c.top+e.clientTop,c.left+e.clientLeft,e,s,e.scrollBy.bind(e));f=s.position==="fixed";}if(!f)w(0,0,u,getComputedStyle(u),window.scrollBy.bind(window));};}var h,o,z=function(){var r=document.documentElement,v=Math.ceil(r.scrollHeight>r.clientHeight?r.scrollHeight:r.getBoundingClientRect().height);if(v===h)return;h=v;window.parent.postMessage({jsonrpc:"2.0",method:"ui/notifications/size-changed",params:{height:v}},"*");};if(window.ResizeObserver){o=new ResizeObserver(z);o.observe(document.documentElement);}document.addEventListener("DOMContentLoaded",function(){if(o&&document.body)o.observe(document.body);z();});window.addEventListener("load",z);window.addEventListener("click",function(e){var t=e.composedPath()[0],u;if(!e.isTrusted||e.defaultPrevented||e.button!==0||e.metaKey||e.ctrlKey||e.shiftKey||e.altKey||!t||t.tagName!=="IMG"||t.closest("a[href],button"))return;u=t.currentSrc||t.src;if(u)setTimeout(function(){var g=[],i=-1;if(e.defaultPrevented)return;Array.prototype.forEach.call(document.images,function(m){var v=m.currentSrc||m.src;if(!v||m.closest("a[href],button"))return;if(m===t)i=g.length;g.push({src:v,name:m.alt||m.title||""});});window.parent.postMessage({jsonrpc:"2.0",method:"t3/notifications/open-image",params:{src:u,name:t.alt||t.title||"",images:g,index:i}},"*");});});var K=[],B=[],C={"Backquote":"`","Backslash":"\\","BracketLeft":"[","BracketRight":"]","Comma":",","Digit0":"0","Digit1":"1","Digit2":"2","Digit3":"3","Digit4":"4","Digit5":"5","Digit6":"6","Digit7":"7","Digit8":"8","Digit9":"9","Equal":"=","Minus":"-","Period":".","Quote":"'","Semicolon":";","Slash":"/"};window.addEventListener("message",function(e){var d=e.data,p=d&&d.params;if(e.source===window.parent&&d&&d.jsonrpc==="2.0"&&d.method==="t3/notifications/shortcuts"&&p&&Array.isArray(p.shortcuts)&&Array.isArray(p.blocked)){K=p.shortcuts;B=p.blocked;}});window.addEventListener("keydown",function(e){var t=e.composedPath()[0],c=e.code||"",l=e.key.toLowerCase(),x=/^[a-z]$/.test(l)?[l]:[l,/^Key[A-Z]$/.test(c)?c.slice(3).toLowerCase():"",l==="+"&&!e.shiftKey&&!e.altKey&&!/^Digit/.test(c)?"":C.hasOwnProperty(c)?C[c]:""],f,m=function(s){return s&&s.metaKey===e.metaKey&&s.ctrlKey===e.ctrlKey&&s.shiftKey===e.shiftKey&&s.altKey===e.altKey&&x.indexOf(s.key)>-1;};if(!e.isTrusted||e.isComposing||e.getModifierState("AltGraph")&&!/^[a-z0-9]$/i.test(e.key)||t&&(t.isContentEditable||/^(?:INPUT|TEXTAREA|SELECT)$/.test(t.tagName))||!K.some(m)||B.some(m))return;f=function(v){window.removeEventListener("keydown",f);if(v!==e||e.defaultPrevented)return;e.preventDefault();window.parent.postMessage({jsonrpc:"2.0",method:"t3/notifications/keydown",params:{key:e.key,code:e.code,metaKey:e.metaKey,ctrlKey:e.ctrlKey,shiftKey:e.shiftKey,altKey:e.altKey,repeat:e.repeat}},"*");};window.addEventListener("keydown",f);setTimeout(function(){window.removeEventListener("keydown",f);});},true);}})();"##;

/// `htmlRenderTheme`.
pub struct HtmlRenderTheme {
    pub appearance: ThemeAppearance,
    pub variables: Vec<(&'static str, String)>,
}

pub fn clamp_html_render_height(height: f64) -> i64 {
    (height + 0.5)
        .floor()
        .clamp(HTML_RENDER_MIN_HEIGHT, HTML_RENDER_MAX_HEIGHT) as i64
}

pub fn html_render_theme(
    colors: &ThemeColors,
    appearance: ThemeAppearance,
    fonts: HtmlRenderFonts,
) -> HtmlRenderTheme {
    let fixed: [&str; 9] = match appearance {
        ThemeAppearance::Light => [
            "#10b981", "#047857", "#3b82f6", "#1d4ed8", "#0d9488", "#d97706", "#9333ea", "#e11d48",
            "#65a30d",
        ],
        ThemeAppearance::Dark => [
            "#10b981", "#34d399", "#3b82f6", "#60a5fa", "#2dd4bf", "#fbbf24", "#c084fc", "#fb7185",
            "#a3e635",
        ],
    };
    let [
        success,
        success_foreground,
        info,
        info_foreground,
        chart @ ..,
    ] = fixed;
    let color = |role: &str| colors.get(role).cloned().unwrap_or_default();
    let mut variables: Vec<(&'static str, String)> = [
        ("--background", "canvas"),
        ("--foreground", "text"),
        ("--muted", "muted"),
        ("--muted-foreground", "mutedForeground"),
        ("--card", "surface"),
        ("--card-foreground", "text"),
        ("--popover", "surfaceOverlay"),
        ("--popover-foreground", "text"),
        ("--secondary", "secondary"),
        ("--secondary-foreground", "secondaryForeground"),
        ("--border", "border"),
        ("--input", "input"),
        ("--ring", "focus"),
        ("--primary", "messageAction"),
        ("--primary-foreground", "messageActionForeground"),
        ("--accent", "accent"),
        ("--accent-foreground", "accentForeground"),
        ("--accent-surface", "accentSurface"),
        ("--accent-surface-foreground", "accentSurfaceForeground"),
        ("--destructive", "error"),
        ("--destructive-foreground", "errorForeground"),
        ("--destructive-surface", "errorSurface"),
        ("--warning", "warning"),
        ("--warning-foreground", "warningForeground"),
        ("--warning-surface", "warningSurface"),
    ]
    .into_iter()
    .map(|(name, role)| (name, color(role)))
    .collect();
    for (name, value) in [
        ("--success", success),
        ("--success-foreground", success_foreground),
        ("--info", info),
        ("--info-foreground", info_foreground),
    ] {
        variables.push((name, value.to_owned()));
    }
    variables.push(("--code-background", color("codeBackground")));
    variables.push(("--code-foreground", color("codeForeground")));
    variables.push(("--chart-1", color("accent")));
    for (name, value) in [
        "--chart-2",
        "--chart-3",
        "--chart-4",
        "--chart-5",
        "--chart-6",
    ]
    .into_iter()
    .zip(chart)
    {
        variables.push((name, value.to_owned()));
    }
    variables.push(("--radius", "0.625rem".to_owned()));
    variables.push(("--font-sans", fonts.sans.to_owned()));
    variables.push(("--font-mono", fonts.mono.to_owned()));
    HtmlRenderTheme {
        appearance,
        variables,
    }
}

pub fn html_render_theme_fragment(theme: &HtmlRenderTheme) -> String {
    let variables: Map<String, Value> = theme
        .variables
        .iter()
        .map(|(name, value)| ((*name).to_owned(), Value::from(value.as_str())))
        .collect();
    let theme = json!({ "appearance": appearance_name(theme.appearance), "variables": variables });
    format!(
        "#t3-theme={}",
        ortres_shared::agent_awareness::encode_uri_component(&theme.to_string())
    )
}

fn root_rule(theme: &HtmlRenderTheme) -> String {
    let declarations: String = theme
        .variables
        .iter()
        .map(|(name, value)| format!("{name}:{value};"))
        .collect();
    format!(
        ":root{{color-scheme:{};{declarations}}}",
        appearance_name(theme.appearance)
    )
}

/// JavaScript's `\s`, which differs from the `regex` crate's.
pub(super) const JS_SPACE: &str =
    r"\t-\r \x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}\x{feff}";

/// `pattern` with `SPACE` standing for the characters of `\s` inside a class.
pub(super) fn js_regex(pattern: &str) -> Option<Regex> {
    Regex::new(&pattern.replace("SPACE", JS_SPACE)).ok()
}

struct Patterns {
    charset: Regex,
    viewport: Regex,
    template: Regex,
    head: Regex,
    html: Regex,
    doctype: Regex,
}

static PATTERNS: LazyLock<Option<Patterns>> = LazyLock::new(|| {
    let attributes = r#"(?:[SPACE](?:[^"'<>]|"[^"]*"|'[^']*')*)?"#;
    Some(Patterns {
        charset: js_regex(r"(?i-u:<meta)[SPACE][^<>]*(?i-u:charset)")?,
        viewport: js_regex(
            r#"(?i-u:<meta)[SPACE](?:[^"'<>]|"[^"]*"|'[^']*')*(?i-u:name)[SPACE]*=[SPACE]*["']?(?i-u:viewport)"#,
        )?,
        template: js_regex(&format!(r"<(/?)(?i-u:template){attributes}/?>"))?,
        head: js_regex(&format!(r"(?i-u:<head){attributes}>"))?,
        html: js_regex(&format!(r"(?i-u:<html){attributes}>"))?,
        doctype: js_regex(r"^[SPACE]*(?i-u:<!doctype)[^>]*>")?,
    })
});

const RAW_TEXT_ELEMENTS: [&str; 9] = [
    "script", "style", "textarea", "title", "xmp", "iframe", "noembed", "noframes", "noscript",
];

fn starts_with_ignore_case(text: &[u8], prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix.as_bytes()))
}

/// The end of the first `</name\s*>` from `from`, or of the text.
fn closing_tag_end(text: &str, from: usize, name: &str) -> usize {
    let mut at = from;
    while let Some(found) = text[at..].find("</") {
        let start = at + found + 2;
        if starts_with_ignore_case(&text.as_bytes()[start..], name) {
            let rest = text[start + name.len()..].trim_start_matches(is_js_space);
            if rest.starts_with('>') {
                return text.len() - rest.len() + 1;
            }
        }
        at = start;
    }
    text.len()
}

/// The end of the inert content that starts at `at`, which is a `<`.
fn inert_end(text: &str, at: usize) -> Option<usize> {
    let rest = &text.as_bytes()[at + 1..];
    if rest.starts_with(b"!--") {
        return Some(
            text[at + 4..]
                .find("-->")
                .map_or(text.len(), |found| at + 4 + found + 3),
        );
    }
    let ends_here = |name: &str| {
        starts_with_ignore_case(rest, name)
            && !rest
                .get(name.len())
                .is_some_and(|next| next.is_ascii_alphanumeric() || *next == b'_')
    };
    if let Some(name) = RAW_TEXT_ELEMENTS.into_iter().find(|name| ends_here(name)) {
        return Some(closing_tag_end(text, at + 1 + name.len(), name));
    }
    ends_here("plaintext").then_some(text.len())
}

/// Blank inert content without shifting offsets so it cannot receive the bootstrap.
fn blank_non_markup(html: &str, patterns: &Patterns) -> String {
    let mut scan = String::with_capacity(html.len());
    let mut copied = 0;
    let mut at = 0;
    while let Some(found) = html[at..].find('<') {
        let start = at + found;
        match inert_end(html, start) {
            Some(end) => {
                scan.push_str(&html[copied..start]);
                scan.extend(std::iter::repeat_n(' ', end - start));
                copied = end;
                at = end;
            }
            None => at = start + 1,
        }
    }
    scan.push_str(&html[copied..]);

    let mut blanked = String::with_capacity(scan.len());
    let mut depth = 0_usize;
    let mut start = 0;
    let mut kept = 0;
    for found in patterns.template.captures_iter(&scan) {
        let Some(tag) = found.get(0) else { continue };
        if found.get(1).is_none_or(|slash| slash.is_empty()) {
            if depth == 0 {
                start = tag.start();
            }
            depth += 1;
        } else if depth > 0 {
            depth -= 1;
            if depth == 0 {
                blanked.push_str(&scan[kept..start]);
                blanked.extend(std::iter::repeat_n(' ', tag.end() - start));
                kept = tag.end();
            }
        }
    }
    if depth > 0 {
        blanked.push_str(&scan[kept..start]);
        blanked.extend(std::iter::repeat_n(' ', scan.len() - start));
        kept = scan.len();
    }
    blanked.push_str(&scan[kept..]);
    blanked
}

/// Where the first `units` UTF-16 units of `text` end.
fn utf16_prefix_end(text: &str, units: usize) -> usize {
    let mut seen = 0;
    for (at, character) in text.char_indices() {
        seen += character.len_utf16();
        if seen > units {
            return at;
        }
    }
    text.len()
}

fn bootstrap_markup(html: &str, scan: &str, patterns: &Patterns) -> String {
    let dark = html_render_theme(
        &T3_CODE_DARK_THEME_COLORS,
        ThemeAppearance::Dark,
        HTML_RENDER_DEFAULT_FONTS,
    );
    let light = html_render_theme(
        &T3_CODE_LIGHT_THEME_COLORS,
        ThemeAppearance::Light,
        HTML_RENDER_DEFAULT_FONTS,
    );
    // Offsets are the same in both, and the page's own units decide where the window ends.
    let start = &scan.as_bytes()[..utf16_prefix_end(html, 4096)];
    let charset = if patterns.charset.is_match(&String::from_utf8_lossy(start)) {
        ""
    } else {
        r#"<meta charset="utf-8">"#
    };
    let viewport = if patterns.viewport.is_match(scan) {
        ""
    } else {
        r#"<meta name="viewport" content="width=device-width, initial-scale=1">"#
    };
    format!(
        r#"{charset}{viewport}<style id="t3-theme">{}@media (prefers-color-scheme: light){{{}}}{BASE_CSS}</style><script>{BOOTSTRAP_SCRIPT}</script>"#,
        root_rule(&dark),
        root_rule(&light),
    )
}

/// `injectHtmlRenderBootstrap`. `None` only if a pattern does not compile.
pub fn inject_html_render_bootstrap(html: &str) -> Option<String> {
    let patterns = PATTERNS.as_ref()?;
    let scan = blank_non_markup(html, patterns);
    let markup = bootstrap_markup(html, &scan, patterns);
    let insert = |at: usize, text: &str| Some(format!("{}{text}{}", &html[..at], &html[at..]));
    if let Some(head) = patterns.head.find(&scan) {
        return insert(head.end(), &markup);
    }
    let head = format!("<head>{markup}</head>");
    if let Some(open) = patterns.html.find(&scan) {
        return insert(open.end(), &head);
    }
    if let Some(doctype) = patterns.doctype.find(html) {
        return insert(doctype.end(), &head);
    }
    Some(format!("<!doctype html>{head}{html}"))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use sha2::{Digest as _, Sha256};

    use super::*;

    fn sha(text: &str) -> String {
        hex::encode(Sha256::digest(text.as_bytes()))
    }

    // Each hash is of what TypeScript makes of the same input.
    #[test]
    fn writes_the_page_that_typescript_writes() {
        for (html, expected) in [
            (
                "",
                "e9b2651aa208daa00a98eee527c6485513f5cc2bbdaa713e85afad5927ee7ec0",
            ),
            (
                r#"<!doctype html><html><head lang="en"><title>x</title></head><body></body></html>"#,
                "d4fdf00970103bed834676c523da727fca1ca0911ebb81dfaefee8e9450600a7",
            ),
            (
                "<html lang=en><body>x",
                "248d35b020cf106396c8389078a4f20a2b8af1b032526699baa57eac9f7df21a",
            ),
            (
                " <!DOCTYPE html><p>x",
                "4b4ae2b9c9ee98a4b4791ec6d6d11a378edc35d34997e0dc31c2cd83c0c3a034",
            ),
            (
                r#"<!-- <head> --><template><head></template><script>"<head>"</script><meta charset=x><meta name="viewport" content=y><p>"#,
                "d4fb88727436b1f431f7de34a2ec7448c46bd1e23927d2f2c77d9934c3c02b52",
            ),
        ] {
            let prepared = inject_html_render_bootstrap(html).expect("patterns");
            assert_eq!(sha(&prepared), expected, "{html}");
        }
    }

    #[test]
    fn writes_the_theme_fragment_that_typescript_writes() {
        for (colors, appearance, expected) in [
            (
                &*T3_CODE_DARK_THEME_COLORS,
                ThemeAppearance::Dark,
                "3f3502604a506c88a0d116d6402625723da81fa3967392b4e8db467e24849b80",
            ),
            (
                &*T3_CODE_LIGHT_THEME_COLORS,
                ThemeAppearance::Light,
                "8fa502f56b9d3e84310eb58629f624ae0d7d447626ae33ed05b01dfab4e7eefb",
            ),
        ] {
            let theme = html_render_theme(colors, appearance, HTML_RENDER_MEASURE_FONTS);
            assert_eq!(sha(&html_render_theme_fragment(&theme)), expected);
        }
    }
}
