//! Navigation history and the return target of modal pages (F5, #4147).
//!
//! Ported from `apps/web/src/components/sidebar/mainAppLocation.ts`: Settings and
//! Usage open over the last main-app view, utility pages (`/pull-requests`,
//! `/issues`, `/workflows`, `/projects/*`) do not replace that view, and closing a
//! modal lands back where it was opened without rendering an intermediate page.

use super::route::{Route, ThreadRouteTarget};

/// One way of going somewhere. Every change of the route is one of these.
#[derive(Clone, Debug)]
pub enum Step {
    Open(Route),
    Replace(Route),
    Back,
    Forward,
    CloseModal,
}

#[derive(Clone, Debug)]
pub struct Navigator {
    history: Vec<Route>,
    index: usize,
    initial_index: usize,
    main_app_href: Option<Route>,
    main_app_pathname: Option<String>,
    modal_return_href: Option<Route>,
    modal_return_index: Option<usize>,
    modal_return_thread_target: Option<ThreadRouteTarget>,
}

impl Navigator {
    pub fn new(initial: Route) -> Self {
        let initial = initial.canonicalized();
        let mut navigator = Self {
            history: Vec::new(),
            index: 0,
            initial_index: 0,
            main_app_href: None,
            main_app_pathname: None,
            modal_return_href: None,
            modal_return_index: None,
            modal_return_thread_target: None,
        };
        navigator.history.push(initial.clone());
        navigator.record(&initial, 0);
        navigator
    }

    pub fn route(&self) -> &Route {
        &self.history[self.index]
    }

    pub fn can_go_back(&self) -> bool {
        self.index > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.index + 1 < self.history.len()
    }

    pub fn main_app_href(&self) -> Route {
        self.main_app_href
            .clone()
            .unwrap_or_else(|| Route::parse("/"))
    }

    pub fn main_app_pathname(&self) -> Option<&str> {
        self.main_app_pathname.as_deref()
    }

    pub fn modal_return_href(&self) -> Option<&Route> {
        self.modal_return_href.as_ref()
    }

    pub fn modal_return_thread_target(&self) -> Option<&ThreadRouteTarget> {
        self.modal_return_thread_target.as_ref()
    }

    /// The route after `step`, or `None` when there is nowhere to go.
    pub fn step(&mut self, step: &Step) -> Option<Route> {
        match step {
            Step::Open(route) => Some(self.navigate(route.clone())),
            Step::Replace(route) => Some(self.replace(route.clone())),
            Step::Back => self.back(),
            Step::Forward => self.forward(),
            Step::CloseModal => self.close_modal(),
        }
    }

    /// Navigate to a new route, dropping the forward entries of the previous
    /// branch. Returns the canonical route that became current.
    pub fn navigate(&mut self, route: Route) -> Route {
        let route = route.canonicalized();
        self.history.truncate(self.index + 1);
        self.history.push(route.clone());
        self.index = self.history.len() - 1;
        self.record(&route, self.index);
        route
    }

    /// Replace the current entry (used by a modal that has no opener, and by
    /// closing a modal whose opening page was never recorded).
    pub fn replace(&mut self, route: Route) -> Route {
        let route = route.canonicalized();
        self.history[self.index] = route.clone();
        self.record(&route, self.index);
        route
    }

    pub fn back(&mut self) -> Option<Route> {
        if !self.can_go_back() {
            return None;
        }
        self.index -= 1;
        let route = self.history[self.index].clone();
        self.record(&route, self.index);
        Some(route)
    }

    pub fn forward(&mut self) -> Option<Route> {
        if !self.can_go_forward() {
            return None;
        }
        self.index += 1;
        let route = self.history[self.index].clone();
        self.record(&route, self.index);
        Some(route)
    }

    /// Close Settings, Usage or an agent create frame and land on the page that
    /// opened it. The modal entry and everything after it leave history, so the
    /// page between never renders and forward history drops the modal.
    pub fn close_modal(&mut self) -> Option<Route> {
        let target = self
            .modal_return_href
            .clone()
            .or_else(|| self.main_app_href.clone())
            .unwrap_or_else(|| Route::parse("/"));
        match self.modal_return_index {
            Some(return_index) if return_index < self.history.len() => {
                self.history.truncate(return_index + 1);
                self.history[return_index] = target.clone();
                self.index = return_index;
                self.record(&target, self.index);
                Some(target)
            }
            _ => {
                self.history[self.index] = target.clone();
                self.record(&target, self.index);
                Some(target)
            }
        }
    }

    /// History entries for tests and diagnostics.
    pub fn entries(&self) -> &[Route] {
        &self.history
    }

    pub fn index(&self) -> usize {
        self.index
    }

    pub fn initial_index(&self) -> usize {
        self.initial_index
    }

    fn record(&mut self, route: &Route, index: usize) {
        if route.is_app_modal_page() || route.is_shell_less() {
            return;
        }
        self.modal_return_href = Some(route.clone());
        self.modal_return_index = Some(index);
        self.modal_return_thread_target = route.thread_target();
        if !route.is_sidebar_utility_page() {
            self.main_app_href = Some(route.clone());
            self.main_app_pathname = Some(route.pathname().to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn back_and_forward_walk_history_and_drop_forward_on_navigate() {
        let mut nav = Navigator::new(Route::parse("/"));
        assert!(!nav.can_go_back());
        assert!(!nav.can_go_forward());
        nav.navigate(Route::parse("/agents"));
        nav.navigate(Route::parse("/marketplace"));
        assert_eq!(nav.route().pathname(), "/marketplace");
        assert_eq!(nav.back().unwrap().pathname(), "/agents");
        assert!(nav.can_go_forward());
        assert_eq!(nav.back().unwrap().pathname(), "/");
        assert!(nav.back().is_none());
        assert_eq!(nav.forward().unwrap().pathname(), "/agents");
        nav.navigate(Route::parse("/usage"));
        assert!(!nav.can_go_forward());
        assert_eq!(nav.entries().len(), 3);
    }

    #[test]
    fn modal_returns_to_the_page_that_opened_it() {
        let mut nav = Navigator::new(Route::parse("/env/thread"));
        nav.navigate(Route::parse("/settings/appearance"));
        assert!(nav.route().is_app_modal_page());
        assert_eq!(nav.modal_return_href().unwrap().pathname(), "/env/thread");
        let closed = nav.close_modal().unwrap();
        assert_eq!(closed.pathname(), "/env/thread");
        assert_eq!(nav.route().pathname(), "/env/thread");
        assert_eq!(nav.entries().len(), 1);
        assert!(!nav.can_go_forward());
        assert_eq!(
            nav.modal_return_thread_target(),
            Some(&ThreadRouteTarget::Server {
                environment_id: "env".to_string(),
                thread_id: "thread".to_string(),
            })
        );
    }

    #[test]
    fn modal_opened_directly_falls_back_to_main_app_or_root() {
        let mut nav = Navigator::new(Route::parse("/settings/providers"));
        assert_eq!(nav.route().pathname(), "/settings/providers");
        assert!(nav.main_app_href().pathname() == "/");
        assert_eq!(nav.close_modal().unwrap().pathname(), "/");
    }

    #[test]
    fn utility_pages_keep_the_main_app_view() {
        let mut nav = Navigator::new(Route::parse("/env/thread"));
        nav.navigate(Route::parse("/pull-requests?state=open"));
        assert_eq!(nav.main_app_href().pathname(), "/env/thread");
        nav.navigate(Route::parse("/settings/general"));
        assert_eq!(
            nav.modal_return_href().unwrap().pathname(),
            "/pull-requests"
        );
        assert_eq!(nav.close_modal().unwrap().pathname(), "/pull-requests");
        assert_eq!(nav.main_app_href().pathname(), "/env/thread");
    }

    #[test]
    fn shell_less_pages_are_never_return_targets() {
        let mut nav = Navigator::new(Route::parse("/pair"));
        assert_eq!(nav.main_app_href().pathname(), "/");
        assert!(nav.modal_return_href().is_none());
        nav.navigate(Route::parse("/env/thread"));
        nav.navigate(Route::parse("/connect"));
        assert_eq!(nav.modal_return_href().unwrap().pathname(), "/env/thread");
    }

    #[test]
    fn navigating_canonicalises_redirects() {
        let mut nav = Navigator::new(Route::parse("/"));
        let route = nav.navigate(Route::parse("/settings"));
        assert_eq!(route.pathname(), "/settings/general");
        assert_eq!(nav.route().pathname(), "/settings/general");
    }
}
