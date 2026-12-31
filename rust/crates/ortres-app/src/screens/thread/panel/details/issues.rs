//! The issues linked to a thread (`ThreadDetailsIssueRows.tsx`).

use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::{row, strings};
use crate::live::{self, Live};
use crate::screens::thread::git::place::Place;
use crate::theme::{self, Theme};

pub struct Issues {
    links: Vec<Value>,
    details: HashMap<String, Option<Value>>,
    expanded: bool,
    /// A list of its own shows every issue; the details card starts with one.
    all: bool,
    recorded: bool,
}

fn key(link: &Value) -> String {
    let text = |name: &str| {
        link[name]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_lowercase()
    };
    format!(
        "{} {} {} {}",
        text("tracker"),
        text("host"),
        text("scope"),
        text("key")
    )
}

impl Issues {
    pub fn new() -> Self {
        Self {
            links: Vec::new(),
            details: HashMap::new(),
            expanded: false,
            all: false,
            recorded: false,
        }
    }

    pub fn listing_all() -> Self {
        Self {
            all: true,
            expanded: true,
            ..Self::new()
        }
    }

    pub fn record(&mut self, links: &[Value]) {
        self.recorded = true;
        self.links = links.to_vec();
    }

    pub fn is_empty(&self) -> bool {
        self.links.is_empty()
    }

    pub fn follow(&mut self, place: &Place, cx: &mut Context<Self>) {
        if self.recorded {
            return;
        }
        let links = place
            .thread
            .as_ref()
            .and_then(|thread| thread.get("issues")?.as_array())
            .map_or(&[][..], Vec::as_slice);
        if links != self.links {
            self.links = links.to_vec();
            cx.notify();
        }
        self.load(cx);
    }

    fn shown(&self) -> &[Value] {
        let count = if self.expanded { self.links.len() } else { 1 };
        self.links.get(..count).unwrap_or(&self.links)
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let config = Live::get(cx).and_then(Live::server_config);
        let reads = config.is_some_and(|config| {
            config.pointer("/environment/capabilities/issues") == Some(&Value::Bool(true))
        });
        if !reads {
            return;
        }
        for link in self.shown().to_vec() {
            let key = key(&link);
            if self.details.contains_key(&key) {
                continue;
            }
            self.details.insert(key.clone(), None);
            let request = json!({
                "projectId": link["projectId"],
                "tracker": link["tracker"],
                "host": link["host"],
                "scope": link["scope"],
                "key": link["key"],
            });
            live::call(
                cx,
                "issues.detail",
                request,
                move |this: &mut Self, answer, cx| {
                    // Without an answer the row keeps what was known when the issue was linked.
                    if let Ok(detail) = answer {
                        this.details.insert(key, Some(detail));
                        cx.notify();
                    }
                },
            );
        }
    }

    fn render_issue(&self, index: usize, link: &Value, theme: &Theme) -> impl IntoElement {
        let detail = self.details.get(&key(link)).and_then(Option::as_ref);
        let title = detail.and_then(|detail| detail["title"].as_str());
        let title = title.or_else(|| link["title"].as_str()).unwrap_or_default();
        let shown_key = link["displayKey"].as_str().unwrap_or_default().to_owned();
        let muted = theme.colors.muted_foreground;
        let (icon, tone) = match detail.map(|detail| &detail["state"]) {
            None => (IconName::CircleDot, muted),
            Some(state) if state["category"] == "open" => {
                (IconName::CircleDot, theme.colors.success_foreground)
            }
            Some(state) if state["closeReason"].as_str().unwrap_or("completed") != "completed" => {
                (IconName::CircleSlash, muted)
            }
            Some(_) => (
                IconName::CircleCheck,
                theme::github_alert_colors(theme, "important").1,
            ),
        };
        let icon = Icon::new(icon).size(px(16.)).text_color(tone);
        let name = strings::ISSUE
            .replace("{key}", &shown_key)
            .replace("{title}", title);
        let comments = detail.and_then(|detail| detail["commentCount"].as_u64());
        let url = link["url"].as_str().unwrap_or_default().to_owned();
        v_flex()
            .w_full()
            .pb_1p5()
            .child(
                row::title(
                    SharedString::from(format!("issue-{index}")),
                    name.clone(),
                    icon,
                    title.to_owned(),
                    theme,
                )
                .tooltip(name)
                .on_click(move |_, _, cx| cx.open_url(&url)),
            )
            .child(
                h_flex()
                    .h_5()
                    .gap_1p5()
                    .pl_9()
                    .pr_2p5()
                    .text_xs()
                    .text_color(theme.colors.muted_foreground)
                    .child(shown_key)
                    .children(comments.filter(|count| *count > 0).map(|count| {
                        h_flex()
                            .gap_0p5()
                            .child(Icon::new(IconName::MessageSquare).size(px(12.)))
                            .child(count.to_string())
                    })),
            )
    }
}

impl Render for Issues {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let shown = self.shown().iter().enumerate();
        let rows: Vec<_> = shown
            .map(|(index, link)| self.render_issue(index, link, &theme))
            .collect();
        let (remaining, expanded) = (self.links.len().saturating_sub(1), self.expanded);
        v_flex()
            .w_full()
            .children(rows)
            .when(remaining > 0 && !self.all, |list| {
                list.child(
                    row::show_more("issues-more", expanded, remaining, &theme).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.expanded = !this.expanded;
                            this.load(cx);
                            cx.notify();
                        }),
                    ),
                )
            })
    }
}
