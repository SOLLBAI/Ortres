//! The panel's tabs of the browser: one for every page of the thread
//! (`agentOpenedPreviews.ts` and `useRightPanelSurfaceClose.ts`).

use gpui_kit::*;

use super::PanelView;
use super::browser::{BrowserView, PagesChanged};
use super::tabs::{is_browser, title};
use crate::screens::thread::page::PanelTab;

impl PanelView {
    pub(super) fn browser(&self) -> Option<Entity<BrowserView>> {
        let held = self.others.iter();
        let held = held.filter(|(tab, _)| *tab == PanelTab::Browser);
        held.filter_map(|(_, view)| view.clone().downcast().ok())
            .next()
    }

    pub(super) fn watch_pages(&mut self, cx: &mut Context<Self>) {
        if let Some(browser) = self.browser() {
            cx.subscribe(&browser, |this: &mut Self, _, _: &PagesChanged, cx| {
                this.follow_pages(cx);
            })
            .detach();
        }
    }

    fn follow_pages(&mut self, cx: &mut Context<Self>) {
        let Some(browser) = self.browser() else {
            return;
        };
        let sessions = &browser.read(cx).sessions;
        if !sessions.loaded() {
            return;
        }
        let all: Vec<String> = sessions.all().map(|page| page.tab_id.clone()).collect();
        let shown = sessions.all().filter(|page| !page.hidden);
        let shown: Vec<String> = shown.map(|page| page.tab_id.clone()).collect();
        let mut tabs = self.tabs.clone();
        tabs.follow_pages(&all, &shown);
        if tabs == self.tabs {
            // Only what a tab is called may be new.
            cx.notify();
        } else {
            self.tabs = tabs;
            self.changed(cx);
        }
    }

    /// Tells the browser which page is looked at, if any.
    pub(super) fn sync_page(&self, browser: &Entity<BrowserView>, cx: &mut Context<Self>) {
        let current = self.tabs.current();
        let shown = self.tabs.open && current.is_some_and(is_browser);
        browser.update(cx, |browser, cx| {
            if let Some(PanelTab::Page { id }) = current {
                browser.select(id, cx);
            }
            browser.set_shown(shown, cx);
        });
    }

    /// Opens what the list of the panel names. The browser gets a new page each time.
    pub(super) fn add(&mut self, tab: PanelTab, window: &mut Window, cx: &mut Context<Self>) {
        let browser = self.browser().filter(|_| tab == PanelTab::Browser);
        self.show(tab, window, cx);
        if let Some(browser) = browser {
            browser.update(cx, |browser, cx| {
                if browser.can_open(cx) {
                    browser.new_page(cx);
                }
            });
        }
    }

    pub(super) fn close_pages(&self, gone: &[PanelTab], cx: &mut Context<Self>) {
        let Some(browser) = self.browser() else {
            return;
        };
        for tab in gone {
            if let PanelTab::Page { id } = tab {
                browser.update(cx, |browser, cx| browser.close_page(id, cx));
            }
        }
    }

    pub(super) fn reopen_page(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.show(PanelTab::Browser, window, cx);
        if let Some(browser) = self.browser() {
            browser.update(cx, |browser, cx| browser.reopen(id, cx));
        }
    }

    pub(super) fn tab_title(&self, tab: &PanelTab, cx: &App) -> String {
        if let (PanelTab::Page { id }, Some(browser)) = (tab, self.browser())
            && let Some(label) = browser.read(cx).page_title(id)
        {
            return label.to_owned();
        }
        title(tab).to_owned()
    }
}
