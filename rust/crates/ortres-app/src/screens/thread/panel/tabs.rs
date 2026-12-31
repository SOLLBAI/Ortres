//! Which tabs the right panel has open, and how that is remembered per thread
//! (`apps/web/src/rightPanelStore.ts`).

use serde_json::{Value, json};

use super::strings;
use crate::screens::thread::page::PanelTab;

/// Under this name the panels are kept in the app's own preferences.
pub const PREFERENCE: &str = "nativeRightPanels";
/// Threads whose panel is remembered; the ones used longest ago are forgotten first.
const REMEMBERED: usize = 100;

pub const DEFAULT_WIDTH: f32 = 540.;
pub const MIN_WIDTH: f32 = 360.;
/// The part of the window the panel may take.
const MAX_SHARE: f32 = 0.7;

/// The width of the panel over the chat (`RightPanelSheet.tsx`).
pub fn sheet_width(window: f32) -> f32 {
    if window <= 760. {
        (window * 0.88).min(384.)
    } else {
        (window * 0.42).clamp(320., 448.)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tabs {
    pub open: bool,
    pub maximized: bool,
    pub width: f32,
    pub tabs: Vec<PanelTab>,
    pub active: usize,
}

impl Default for Tabs {
    fn default() -> Self {
        Self {
            open: false,
            maximized: false,
            width: DEFAULT_WIDTH,
            tabs: Vec::new(),
            active: 0,
        }
    }
}

/// A file has one tab, whatever line it was opened at.
pub fn same_tab(left: &PanelTab, right: &PanelTab) -> bool {
    match (left, right) {
        (PanelTab::File { path: left, .. }, PanelTab::File { path: right, .. }) => left == right,
        _ => left == right,
    }
}

/// Whether the browser fills the tab.
pub fn is_browser(tab: &PanelTab) -> bool {
    *tab == PanelTab::Browser || is_page(tab)
}

fn is_page(tab: &PanelTab) -> bool {
    matches!(tab, PanelTab::Page { .. })
}

pub fn title(tab: &PanelTab) -> &str {
    match tab {
        PanelTab::Details => strings::DETAILS,
        PanelTab::Changes => strings::DIFF,
        PanelTab::Files => strings::FILES,
        PanelTab::File { path, .. } => super::shared::file_name(path),
        PanelTab::Terminal => strings::TERMINAL,
        PanelTab::Browser | PanelTab::Page { .. } => strings::BROWSER,
        PanelTab::Device => strings::DEVICE,
        PanelTab::Servers => strings::SERVERS,
        PanelTab::Related => strings::RELATED,
        PanelTab::SideChat { .. } => strings::SIDE_CHAT,
        PanelTab::PullRequest { label, .. } => label,
    }
}

fn name(tab: &PanelTab) -> String {
    match tab {
        PanelTab::Details => "details".into(),
        PanelTab::Changes => "diff".into(),
        PanelTab::Files => "files".into(),
        PanelTab::File { path, .. } => format!("file:{path}"),
        PanelTab::Terminal => "terminal".into(),
        PanelTab::Browser => "browser".into(),
        PanelTab::Page { id } => format!("browser:{id}"),
        PanelTab::Device => "device".into(),
        PanelTab::Servers => "servers".into(),
        PanelTab::Related => "related".into(),
        PanelTab::SideChat { thread } => format!("side:{thread}"),
        PanelTab::PullRequest { query, .. } => format!("pr:{query}"),
    }
}

/// The tab for the query of a pull request page's address.
pub fn pull_request_tab(query: &str) -> Option<PanelTab> {
    let number = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("number="))?;
    Some(PanelTab::PullRequest {
        query: query.to_owned(),
        label: format!("#{}", number.parse::<u64>().ok()?),
    })
}

fn tab_named(name: &str) -> Option<PanelTab> {
    Some(match name {
        "details" => PanelTab::Details,
        "diff" => PanelTab::Changes,
        "files" => PanelTab::Files,
        "terminal" => PanelTab::Terminal,
        "browser" => PanelTab::Browser,
        name if name.starts_with("browser:") => PanelTab::Page {
            id: Some(&name[8..]).filter(|it| !it.is_empty())?.to_owned(),
        },
        "device" => PanelTab::Device,
        "servers" => PanelTab::Servers,
        "related" => PanelTab::Related,
        name if name.starts_with("side:") => PanelTab::SideChat {
            thread: Some(&name[5..]).filter(|it| !it.is_empty())?.to_owned(),
        },
        name if name.starts_with("pr:") => pull_request_tab(&name[3..])?,
        _ => PanelTab::File {
            path: name
                .strip_prefix("file:")
                .filter(|path| !path.is_empty())?
                .to_owned(),
            line: None,
        },
    })
}

impl Tabs {
    pub fn current(&self) -> Option<&PanelTab> {
        self.tabs.get(self.active)
    }

    /// Opens the panel on `tab`, which is added at the end when it is not there yet.
    pub fn show(&mut self, mut tab: PanelTab) {
        self.open = true;
        // The browser is its latest page once it has one, and a page takes the empty tab's place.
        if tab == PanelTab::Browser {
            let page = self.current().filter(|it| is_page(it));
            if let Some(page) = page.or_else(|| self.tabs.iter().rfind(|it| is_page(it))) {
                tab = page.clone();
            }
        } else if is_page(&tab)
            && let Some(index) = self.tabs.iter().position(|it| *it == PanelTab::Browser)
        {
            self.close(index);
        }
        match self.tabs.iter().position(|held| same_tab(held, &tab)) {
            Some(index) => {
                self.tabs[index] = tab;
                self.active = index;
            }
            None => {
                self.tabs.push(tab);
                self.active = self.tabs.len() - 1;
            }
        }
    }

    /// Keeps a tab for every page of the thread (`reconcileBrowserSurfaces`): `all` are the
    /// pages the server has, `shown` those it wants a tab for.
    pub fn follow_pages(&mut self, all: &[String], shown: &[String]) {
        let current = self.current().cloned();
        let had_pages = self.tabs.iter().any(is_page);
        self.tabs
            .retain(|tab| !matches!(tab, PanelTab::Page { id } if !all.contains(id)));
        let added: Vec<PanelTab> = shown
            .iter()
            .map(|id| PanelTab::Page { id: id.clone() })
            .filter(|tab| !self.tabs.contains(tab))
            .collect();
        if !added.is_empty() {
            self.tabs.retain(|tab| *tab != PanelTab::Browser);
            self.tabs.extend(added);
        }
        let held = |tab: &PanelTab| self.tabs.iter().position(|it| it == tab);
        self.active = match current {
            // The list of what can be opened stays.
            None => self.tabs.len(),
            Some(PanelTab::Browser) => {
                held(&PanelTab::Browser).unwrap_or_else(|| self.tabs.len().saturating_sub(1))
            }
            Some(tab) => held(&tab)
                .or_else(|| self.tabs.iter().position(is_page))
                .unwrap_or(0),
        };
        if had_pages && self.tabs.is_empty() {
            self.open = false;
        }
    }

    pub fn close(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        self.tabs.remove(index);
        if index < self.active {
            self.active -= 1;
        }
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
    }

    pub fn close_others(&mut self, index: usize) {
        if index < self.tabs.len() {
            self.tabs = vec![self.tabs.swap_remove(index)];
            self.active = 0;
        }
    }

    pub fn close_right(&mut self, index: usize) {
        self.tabs.truncate(index + 1);
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
    }

    pub fn close_all(&mut self) {
        self.tabs.clear();
        self.active = 0;
    }

    pub fn move_tab(&mut self, from: usize, to: usize) {
        if from >= self.tabs.len() || to >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = if self.active == from {
            to
        } else if from < self.active && to >= self.active {
            self.active - 1
        } else if from > self.active && to <= self.active {
            self.active + 1
        } else {
            self.active
        };
    }

    /// The width that fits a window this wide.
    pub fn width_in(&self, window: f32) -> f32 {
        self.width.min(window * MAX_SHARE).max(MIN_WIDTH)
    }

    fn to_value(&self, thread: &str) -> Value {
        json!({
            "thread": thread,
            "open": self.open,
            "maximized": self.maximized,
            "width": self.width.round(),
            "tabs": self.tabs.iter().map(name).collect::<Vec<_>>(),
            "active": self.active,
        })
    }

    /// What `stored` holds for `thread`. Tabs that this version cannot show are left out.
    pub fn read(stored: Option<&Value>, thread: &str, known: impl Fn(&PanelTab) -> bool) -> Self {
        let held = stored
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|panel| panel["thread"] == thread);
        let Some(held) = held else {
            return Self::default();
        };
        let flag = |key: &str| held[key].as_bool().unwrap_or(false);
        let active = held["active"].as_u64().unwrap_or(0) as usize;
        let mut tabs = Self {
            open: flag("open"),
            maximized: flag("maximized"),
            width: held["width"]
                .as_f64()
                .map_or(DEFAULT_WIDTH, |width| width as f32)
                .max(MIN_WIDTH),
            ..Self::default()
        };
        for (index, name) in held["tabs"].as_array().into_iter().flatten().enumerate() {
            let Some(tab) = name.as_str().and_then(tab_named).filter(|tab| known(tab)) else {
                continue;
            };
            if index <= active {
                tabs.active = tabs.tabs.len();
            }
            tabs.tabs.push(tab);
        }
        tabs
    }

    /// The new value of the preference, with this thread's panel in front.
    pub fn write(&self, stored: Option<&Value>, thread: &str) -> Value {
        let mut panels = vec![self.to_value(thread)];
        let others = stored.and_then(Value::as_array).into_iter().flatten();
        panels.extend(
            others
                .filter(|panel| panel["thread"] != thread)
                .take(REMEMBERED - 1)
                .cloned(),
        );
        Value::Array(panels)
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn file(path: &str) -> PanelTab {
        PanelTab::File {
            path: path.to_owned(),
            line: None,
        }
    }

    fn tabs() -> Tabs {
        let mut tabs = Tabs::default();
        for tab in [
            PanelTab::Changes,
            PanelTab::Files,
            file("a.rs"),
            file("b.rs"),
        ] {
            tabs.show(tab);
        }
        tabs
    }

    fn page(id: &str) -> PanelTab {
        PanelTab::Page { id: id.to_owned() }
    }

    fn ids(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|&id| id.to_owned()).collect()
    }

    #[test]
    fn every_page_of_the_thread_has_a_tab() {
        let mut tabs = Tabs::default();
        tabs.show(PanelTab::Files);
        tabs.show(PanelTab::Browser);
        tabs.follow_pages(&ids(&["a", "b", "quiet"]), &ids(&["a", "b"]));
        assert_eq!(tabs.tabs, [PanelTab::Files, page("a"), page("b")]);
        assert_eq!(tabs.current(), Some(&page("b")));
        tabs.active = 0;
        tabs.follow_pages(&ids(&["a", "b", "c"]), &ids(&["a", "b", "c"]));
        assert_eq!(tabs.current(), Some(&PanelTab::Files));
        assert_eq!(tabs.tabs.len(), 4);
        tabs.show(PanelTab::Browser);
        assert_eq!(tabs.current(), Some(&page("c")));
        tabs.follow_pages(&ids(&["a"]), &ids(&["a"]));
        assert_eq!(tabs.current(), Some(&page("a")));
        tabs.close(0);
        tabs.follow_pages(&[], &[]);
        assert_eq!(tabs.tabs, []);
        assert!(!tabs.open);
    }

    #[test]
    fn the_empty_browser_tab_gives_way_to_a_page() {
        let mut tabs = Tabs::default();
        tabs.show(PanelTab::Browser);
        tabs.follow_pages(&[], &[]);
        assert_eq!(tabs.tabs, [PanelTab::Browser]);
        tabs.show(page("a"));
        assert_eq!(tabs.tabs, [page("a")]);
        let stored = tabs.write(None, "env/one");
        assert_eq!(Tabs::read(Some(&stored), "env/one", |_| true), tabs);
    }

    #[test]
    fn a_file_opened_again_keeps_its_tab_and_takes_the_new_line() {
        let mut tabs = tabs();
        let again = PanelTab::File {
            path: "a.rs".into(),
            line: Some(7),
        };
        tabs.show(again.clone());
        assert_eq!(tabs.tabs.len(), 4);
        assert_eq!(tabs.current(), Some(&again));
    }

    #[test]
    fn closing_keeps_the_open_tab_in_front() {
        let mut tabs = tabs();
        tabs.active = 2;
        tabs.close(0);
        assert_eq!(tabs.current(), Some(&file("a.rs")));
        tabs.close(1);
        assert_eq!(tabs.current(), Some(&file("b.rs")));
        tabs.close(1);
        assert_eq!(tabs.current(), Some(&PanelTab::Files));
        tabs.close(0);
        assert_eq!(tabs.current(), None);
        assert!(tabs.open);
        tabs.close(3);
    }

    #[test]
    fn closes_the_tabs_beside_one() {
        let mut others = tabs();
        others.close_others(1);
        assert_eq!(others.tabs, [PanelTab::Files]);
        assert_eq!(others.active, 0);
        let mut right = tabs();
        right.close_right(1);
        assert_eq!(right.tabs, [PanelTab::Changes, PanelTab::Files]);
        assert_eq!(right.active, 1);
    }

    #[test]
    fn a_moved_tab_leaves_the_open_one_open() {
        for (from, to) in [(0, 3), (3, 0), (1, 2), (2, 1)] {
            let mut tabs = tabs();
            tabs.active = 1;
            let open = tabs.current().cloned();
            tabs.move_tab(from, to);
            assert_eq!(tabs.current().cloned(), open, "{from} to {to}");
        }
    }

    #[test]
    fn each_thread_gets_its_own_panel_back() {
        let mut first = tabs();
        first.width = 700.;
        first.active = 2;
        let stored = first.write(None, "env/one");
        let stored = Tabs::default().write(Some(&stored), "env/two");
        assert_eq!(Tabs::read(Some(&stored), "env/one", |_| true), first);
        assert_eq!(
            Tabs::read(Some(&stored), "env/three", |_| true),
            Tabs::default()
        );
        let without_files = Tabs::read(Some(&stored), "env/one", |tab| *tab != PanelTab::Files);
        assert_eq!(without_files.current(), Some(&file("a.rs")));
    }

    #[test]
    fn forgets_the_panels_used_longest_ago() {
        let mut stored = None;
        for thread in 0..150 {
            stored = Some(Tabs::default().write(stored.as_ref(), &thread.to_string()));
        }
        let kept = stored.unwrap();
        let kept = kept.as_array().unwrap();
        assert_eq!(kept.len(), REMEMBERED);
        assert_eq!(kept[0]["thread"], "149");
    }

    #[test]
    fn the_width_stays_inside_the_window() {
        let tabs = Tabs {
            width: 2000.,
            ..Tabs::default()
        };
        assert_eq!(tabs.width_in(1000.), 700.);
        assert_eq!(tabs.width_in(400.), MIN_WIDTH);
    }
}
