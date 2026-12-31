//! The rows of subagents (`V2SubagentGroup`, `V2LifecycleRow` and `subagentDisplay.ts` in the web
//! app).

use ortres_client::store::Row;
use ortres_shared::js_text::js_trim;

use crate::screens::thread::timeline::words::I18n;

const MAX_DETAIL_CHARS: usize = 280;

/// Stands for subagents that started together; a click opens it.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentGroup {
    pub key: String,
    pub label: String,
    pub statuses: String,
    pub active: bool,
    pub failed: bool,
    pub expanded: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Agent {
    pub title: String,
    /// The linked environment it works in.
    pub place: Option<String>,
    pub detail: Option<String>,
    pub status: String,
    pub is_done: bool,
    pub failed: bool,
    /// Its thread, which a click opens.
    pub thread: Option<String>,
}

fn is_active(status: &str) -> bool {
    matches!(status, "pending" | "running" | "waiting")
}

pub fn status<'a>(item: &'a Row, live: Option<&'a Row>) -> &'a str {
    live.and_then(|live| live.str("status"))
        .or_else(|| item.str("status"))
        .unwrap_or_default()
}

fn strip_start<'a>(text: &'a str, start: &str) -> Option<&'a str> {
    let head = text.get(..start.len())?;
    head.eq_ignore_ascii_case(start)
        .then(|| &text[start.len()..])
}

/// `formatSubagentDisplayTitle`
fn display_title(title: &str) -> String {
    let title = strip_start(title, "Subagent:").map_or(title, str::trim_start);
    let name = title
        .strip_prefix("/root/")
        .map(|path| path.strip_suffix('/').unwrap_or(path))
        .filter(|path| !path.split('/').any(str::is_empty))
        .and_then(|path| path.rsplit('/').next());
    let words = name.unwrap_or_default();
    let words = words.split(|c: char| c == '_' || c.is_whitespace());
    let words: Vec<String> = words
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            let first = chars.next().into_iter().flat_map(char::to_uppercase);
            first.chain(chars).collect()
        })
        .collect();
    if words.is_empty() {
        title.to_owned()
    } else {
        words.join(" ")
    }
}

/// The end of a link's target that starts after `(`, which may hold brackets of its own.
fn target_end(text: &str) -> Option<usize> {
    let mut depth = 0;
    let mut escaped = false;
    for (at, c) in text.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '(' => depth += 1,
            ')' if depth == 0 => return Some(at),
            ')' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// Links by their words alone.
fn without_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        let link = after.split_once(']').and_then(|(words, tail)| {
            let target = tail.strip_prefix('(').filter(|_| !words.is_empty())?;
            Some((words, &target[target_end(target)? + 1..]))
        });
        let Some((words, tail)) = link else {
            out.push_str(&rest[..=open]);
            rest = after;
            continue;
        };
        let before = &rest[..open];
        out.push_str(before.strip_suffix('!').unwrap_or(before));
        out.push_str(words);
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// `subagentCardDetail`
fn card_detail(text: &str) -> Option<String> {
    let is_filler = strip_start(text, "Child task ended with status")
        .is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'));
    if is_filler {
        return None;
    }
    // Only the start shows; a result can be a whole report.
    let start: String = text.chars().take(MAX_DETAIL_CHARS * 8).collect();
    let mut words = String::new();
    for line in without_links(&start).replace('`', "").lines() {
        let line = line.trim_start();
        let bullet = line.strip_prefix(['-', '*']);
        let line = bullet
            .filter(|rest| rest.starts_with([' ', '\t']))
            .unwrap_or(line);
        for word in line.split_whitespace() {
            if !words.is_empty() {
                words.push(' ');
            }
            words.push_str(word);
        }
    }
    let shown: String = words.chars().take(MAX_DETAIL_CHARS).collect();
    (!shown.is_empty()).then_some(shown)
}

fn status_label(status: &str, i18n: &I18n) -> String {
    match status {
        "pending" => i18n.in_context("subagent status", "Queued"),
        "running" => i18n.in_context("subagent status", "Running"),
        "waiting" => i18n.in_context("subagent status", "Waiting"),
        "idle" => i18n.in_context("subagent status", "Idle · resumable"),
        "completed" => i18n.in_context("subagent status", "Completed"),
        "failed" => i18n.in_context("subagent status", "Failed"),
        _ => i18n.in_context("subagent status", "Stopped"),
    }
}

/// `live` is what the thread knows of the subagent now; the item stays as it was made.
pub fn read(item: &Row, live: Option<&Row>, i18n: &I18n) -> Agent {
    let text = |key: &str| {
        let of = |row: &'_ Row| row.str(key).map(js_trim).unwrap_or_default().to_owned();
        let now = live.filter(|live| live.str(key).is_some());
        Some(of(now.unwrap_or(item))).filter(|text| !text.is_empty())
    };
    let status = status(item, live);
    let is_settled = !is_active(status) && status != "idle";
    let detail = if is_settled {
        text("result").or_else(|| text("progress"))
    } else {
        text("progress").or_else(|| text("result"))
    };
    let remote = item
        .get("remoteChild")
        .or_else(|| live.and_then(|live| live.get("remoteChild")));
    let title = item
        .str("title")
        .map(js_trim)
        .filter(|title| !title.is_empty());
    Agent {
        title: title.map_or_else(|| i18n.t("Subagent"), display_title),
        place: remote
            .and_then(|remote| remote.get("label")?.as_str())
            .map(|label| i18n.with("on {environment}", &[("environment", label)])),
        detail: detail.as_deref().and_then(card_detail),
        status: status_label(status, i18n),
        is_done: status == "completed",
        failed: status == "failed",
        // A linked environment's thread is not one of this server's.
        thread: item
            .str("childThreadId")
            .filter(|_| remote.is_none())
            .map(str::to_owned),
    }
}

/// `subagentGroupSummary` and `summarizeSubagentStatuses`
pub fn group(key: String, statuses: &[&str], expanded: bool, i18n: &I18n) -> AgentGroup {
    let count = |is_it: &dyn Fn(&str) -> bool| {
        let count = statuses.iter().filter(|status| is_it(status)).count();
        (count > 0).then(|| count.to_string())
    };
    let working = count(&is_active);
    let failed = count(&|status| status == "failed");
    let stopped = count(&|status| matches!(status, "cancelled" | "interrupted"));
    let has_failed = failed.is_some();
    let active = working.is_some();
    let parts = [
        working.map(|count| i18n.with("{count} working", &[("count", &count)])),
        count(&|status| status == "completed")
            .map(|count| i18n.with("{count} done", &[("count", &count)])),
        failed.map(|count| i18n.with("{count} failed", &[("count", &count)])),
        stopped.map(|count| i18n.with("{count} stopped", &[("count", &count)])),
        count(&|status| status == "idle")
            .map(|count| i18n.with("{count} idle", &[("count", &count)])),
    ];
    AgentGroup {
        key,
        label: i18n.plural(
            "{count, plural, one {{count} subagent} other {{count} subagents}}",
            statuses.len() as u64,
        ),
        statuses: parts.into_iter().flatten().collect::<Vec<_>>().join(" · "),
        active,
        failed: has_failed,
        expanded,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn agent(item: Value, live: Option<Value>) -> Agent {
        let live = live.map(Row::from);
        read(&Row::from(item), live.as_ref(), &I18n)
    }

    #[test]
    fn names_an_agent_without_its_path() {
        for (title, shown) in [
            ("Subagent: fix tests", "fix tests"),
            ("/root/lead/code_review", "Code Review"),
            ("/root/", "/root/"),
            ("/root/a//b", "/root/a//b"),
            ("/home/x", "/home/x"),
        ] {
            assert_eq!(display_title(title), shown);
        }
    }

    #[test]
    fn shows_words_without_markdown() {
        for (text, shown) in [
            (
                "- read `a.rs`\n* and [b](x(1).md) ![c](d)",
                Some("read a.rs and b c"),
            ),
            ("[not a link] (x)", Some("[not a link] (x)")),
            ("Child task ended with status failed", None),
            ("\n", None),
        ] {
            assert_eq!(card_detail(text).as_deref(), shown);
        }
    }

    #[test]
    fn follows_what_the_thread_knows_now() {
        let item = json!({"type": "subagent", "title": "Look", "status": "running",
            "progress": "reading", "result": null, "childThreadId": "c"});
        let running = agent(item.clone(), None);
        assert_eq!(running.detail.as_deref(), Some("reading"));
        assert_eq!((&*running.status, running.is_done), ("Running", false));
        assert_eq!(running.thread.as_deref(), Some("c"));
        let done = agent(
            item,
            Some(json!({"status": "completed", "result": "found"})),
        );
        assert_eq!(done.detail.as_deref(), Some("found"));
        assert!(done.is_done);
        let remote = agent(
            json!({"type": "subagent", "status": "failed", "childThreadId": "c",
                "remoteChild": {"label": "Mac"}}),
            None,
        );
        assert_eq!(remote.place.as_deref(), Some("on Mac"));
        assert_eq!((&*remote.title, remote.failed), ("Subagent", true));
        assert_eq!(remote.thread, None);
    }

    #[test]
    fn counts_agents_by_what_they_do() {
        let statuses = [
            "running",
            "completed",
            "failed",
            "waiting",
            "interrupted",
            "idle",
        ];
        let group = group("k".into(), &statuses, false, &I18n);
        assert_eq!(group.label, "6 subagents");
        assert_eq!(
            group.statuses,
            "2 working · 1 done · 1 failed · 1 stopped · 1 idle"
        );
        assert!(group.active && group.failed);
    }
}
