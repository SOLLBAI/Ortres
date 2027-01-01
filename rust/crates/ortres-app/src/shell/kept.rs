//! The pages of the window. A main page that can be asked again quietly is kept for a while
//! after it was left, so that coming back shows it as it was.

use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::*;

/// How many left pages are kept: each one holds its data.
const KEPT: usize = 3;

/// A page that is worth keeping after it was left.
pub trait Kept: Render {
    /// The page went out of sight: what it asks for on a timer stops.
    fn leave(&mut self, _: &mut Context<Self>) {}

    /// It came back: ask the server again behind what it shows.
    fn revisit(&mut self, cx: &mut Context<Self>);
}

/// A page with a draft that leaving it would lose. The shell asks it before it goes anywhere.
pub trait Guarded: Render {
    fn unsaved(&self, cx: &App) -> bool;

    /// Asks whether to drop the draft. On a yes, the page drops it and then calls `go`.
    fn ask_leave(&mut self, go: Proceed, window: &mut Window, cx: &mut Context<Self>);
}

/// Goes where the person wanted to go.
pub type Proceed = Box<dyn FnOnce(&mut App)>;

type Hook = Rc<dyn Fn(&mut App)>;

#[derive(Clone)]
pub(super) struct Guard {
    pub unsaved: Rc<dyn Fn(&App) -> bool>,
    pub ask: Rc<dyn Fn(Proceed, &mut App)>,
}

pub(super) struct Page {
    key: String,
    view: AnyView,
    /// What to call when the page is left and when it comes back.
    hooks: Option<(Hook, Hook)>,
    guard: Option<Guard>,
    /// It draws with the theme it was built with, so another theme needs a new one.
    fixed_theme: bool,
}

impl Page {
    pub fn new(key: String, view: AnyView) -> Self {
        Self {
            key,
            view,
            hooks: None,
            guard: None,
            fixed_theme: false,
        }
    }

    pub fn kept<V: Kept>(key: String, view: Entity<V>) -> Self {
        let (left, back) = (view.downgrade(), view.downgrade());
        let leave: Hook = Rc::new(move |cx| {
            let _ = left.update(cx, V::leave);
        });
        let revisit: Hook = Rc::new(move |cx| {
            let _ = back.update(cx, V::revisit);
        });
        Self {
            key,
            view: view.into(),
            hooks: Some((leave, revisit)),
            guard: None,
            fixed_theme: false,
        }
    }

    pub fn guarded<V: Guarded>(key: String, view: Entity<V>, window: AnyWindowHandle) -> Self {
        let (read, ask) = (view.downgrade(), view.downgrade());
        let unsaved = move |cx: &App| read.upgrade().is_some_and(|it| it.read(cx).unsaved(cx));
        let ask = move |go: Proceed, cx: &mut App| {
            let view = ask.clone();
            // The page may be in the middle of its own update, and the window of one.
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| {
                    let _ = view.update(cx, |it, cx| it.ask_leave(go, window, cx));
                });
            });
        };
        Self {
            guard: Some(Guard {
                unsaved: Rc::new(unsaved),
                ask: Rc::new(ask),
            }),
            ..Self::new(key, view.into())
        }
    }

    pub fn with_fixed_theme(self, fixed_theme: bool) -> Self {
        Self {
            fixed_theme,
            ..self
        }
    }

    pub fn view(&self) -> AnyView {
        self.view.clone()
    }
}

/// The view of each place (`main` and the `sheet` over it), and the left ones.
#[derive(Default)]
pub(super) struct Pages {
    shown: HashMap<&'static str, Page>,
    /// The newest last.
    left: Vec<Page>,
}

impl Pages {
    pub fn shown(&self, place: &str) -> Option<AnyView> {
        self.shown.get(place).map(Page::view)
    }

    pub fn guard(&self, place: &str) -> Option<Guard> {
        self.shown.get(place)?.guard.clone()
    }

    /// The view of `key` at `place`: the shown one, or a kept one that comes back.
    pub fn find(&mut self, place: &'static str, key: &str, cx: &mut App) -> Option<AnyView> {
        if let Some(page) = self.shown.get(place)
            && page.key == key
        {
            return Some(page.view());
        }
        let index = self.left.iter().position(|page| page.key == key)?;
        let page = self.left.remove(index);
        let view = page.view();
        if let Some((_, revisit)) = &page.hooks {
            let revisit = revisit.clone();
            cx.defer(move |cx| revisit(cx));
        }
        self.show(place, page, cx);
        Some(view)
    }

    pub fn show(&mut self, place: &'static str, page: Page, cx: &mut App) {
        if let Some(old) = self.shown.insert(place, page) {
            self.put_away(old, cx);
        }
    }

    /// Nothing is shown at `place` any more.
    pub fn close(&mut self, place: &str, cx: &mut App) {
        if let Some(old) = self.shown.remove(place) {
            self.put_away(old, cx);
        }
    }

    fn put_away(&mut self, old: Page, cx: &mut App) {
        if let Some((leave, _)) = &old.hooks {
            let leave = leave.clone();
            cx.defer(move |cx| leave(cx));
            self.left.push(old);
            if self.left.len() > KEPT {
                self.left.remove(0);
            }
        }
    }

    /// Forgets the left pages; those shown stay.
    pub fn forget(&mut self) {
        self.left.clear();
    }

    /// Drops every page but those with something unsaved, so that they are built again.
    pub fn reload(&mut self, cx: &App) {
        self.left.clear();
        self.shown.retain(|_, page| {
            let guard = page.guard.as_ref();
            guard.is_some_and(|guard| (guard.unsaved)(cx))
        });
    }

    /// Drops the pages that would go on drawing with the old theme.
    pub fn drop_fixed_theme(&mut self) {
        self.shown.retain(|_, page| !page.fixed_theme);
        self.left.retain(|page| !page.fixed_theme);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[derive(Default)]
    struct Counted {
        left: usize,
        revisited: usize,
    }

    impl Render for Counted {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    impl Kept for Counted {
        fn leave(&mut self, _: &mut Context<Self>) {
            self.left += 1;
        }

        fn revisit(&mut self, _: &mut Context<Self>) {
            self.revisited += 1;
        }
    }

    #[gpui_kit::test]
    fn a_left_page_comes_back_as_it_was_and_only_three_are_kept(cx: &mut TestAppContext) {
        let mut pages = Pages::default();
        let first = cx.new(|_| Counted::default());
        cx.update(|cx| {
            pages.show("main", Page::kept("a".into(), first.clone()), cx);
            let other = cx.new(|_| Counted::default());
            pages.show("main", Page::kept("b".into(), other), cx);
            let back = pages.find("main", "a", cx).unwrap();
            assert_eq!(back.entity_id(), first.entity_id());
        });
        cx.run_until_parked();
        first.read_with(cx, |page, _| {
            assert_eq!((page.left, page.revisited), (1, 1))
        });
        cx.update(|cx| {
            for key in ["c", "d", "e", "f"] {
                let next = cx.new(|_| Counted::default());
                pages.show("main", Page::kept(key.into(), next), cx);
            }
            assert!(pages.find("main", "a", cx).is_none());
            assert!(pages.find("main", "c", cx).is_some());
        });
    }

    #[gpui_kit::test]
    fn a_page_that_is_not_kept_is_built_again(cx: &mut TestAppContext) {
        let mut pages = Pages::default();
        cx.update(|cx| {
            let thread = cx.new(|_| Counted::default());
            pages.show("main", Page::new("thread".into(), thread.into()), cx);
            let next = cx.new(|_| Counted::default());
            pages.show("main", Page::kept("usage".into(), next), cx);
            assert!(pages.find("main", "thread", cx).is_none());
        });
    }
}
