//! A connected environment for tests that open a dialog in the app window and type into it.

use std::pin::Pin;
use std::sync::{Arc, Mutex};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, App, AppContext as _, TestAppContext, Window, px, size};
use ortres_client::connection::{ConnectionStatus, RpcError, RpcStream};
use ortres_client::store::{Row, ShellSnapshot, ShellState};
use serde_json::{Value, json};

use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};
use crate::live::Live;
use crate::open_app_window;

type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

/// What a method answers; `None` refuses it.
type Answers = fn(&str, &Value) -> Option<Value>;

/// Who was asked, for what, with what.
type Calls = Arc<Mutex<Vec<(String, String, Value)>>>;

struct Environment {
    id: String,
    calls: Calls,
    answers: Answers,
}

impl EnvironmentTransport for Environment {
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Connected
    }
    fn server_config(&self) -> Option<Arc<Value>> {
        Some(Arc::new(json!({
            "environment": {"label": "Work laptop"},
            "settings": {},
            "keybindings": [],
        })))
    }
    fn shell(&self) -> Option<Arc<ShellState>> {
        let project = json!({"id": "p", "title": "Shop", "workspaceRoot": "/work"});
        Some(Arc::new(ShellState {
            snapshot: Some(ShellSnapshot {
                sequence: 1,
                projects: Arc::new(vec![Row::from(project)]),
                threads: Arc::new(Vec::new()),
                older_settled: None,
                removals: 0,
            }),
            ..ShellState::default()
        }))
    }
    fn call(&self, method: String, payload: Value) -> Reply<Value> {
        let answer = (self.answers)(&method, &payload)
            .ok_or_else(|| RpcError::Fail(json!({ "message": "Not now." })));
        self.log(method, payload);
        Box::pin(async move { answer })
    }
    fn subscribe(&self, method: String, payload: Value) -> Reply<RpcStream> {
        self.log(method, payload);
        Box::pin(std::future::pending())
    }
}

impl Environment {
    fn log(&self, method: String, payload: Value) {
        let asked = (self.id.clone(), method, payload);
        self.calls.lock().unwrap().push(asked);
    }
}

/// The app window over one or more such environments.
pub struct Desk {
    calls: Calls,
    pub window: AnyWindowHandle,
    pub runtime: tokio::runtime::Runtime,
}

impl Desk {
    pub fn open(environments: &[&str], answers: Answers, cx: &mut TestAppContext) -> Self {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let data = Data::new(runtime.handle(), || {});
        let calls = Calls::default();
        for id in [LOCAL_ENVIRONMENT].iter().chain(environments) {
            let environment = Environment {
                id: (*id).to_owned(),
                calls: calls.clone(),
                answers,
            };
            data.add_transport(id, Arc::new(environment), None);
        }
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Live::with_data(Arc::new(data)));
        });
        let _opening = cx.update(open_app_window);
        cx.run_until_parked();
        let window = cx.update(|cx| cx.windows()[0]);
        cx.simulate_window_resize(window, size(px(1512.), px(911.)));
        let desk = Self {
            calls,
            window,
            runtime,
        };
        desk.settle(cx);
        desk
    }

    /// Lets the requests out and in, and draws what came of them.
    pub fn settle(&self, cx: &mut TestAppContext) {
        for _ in 0..4 {
            cx.run_until_parked();
            self.runtime.block_on(tokio::task::yield_now());
            cx.run_until_parked();
            self.on(cx, |window, cx| window.render_frame(cx));
        }
    }

    pub fn on<T>(
        &self,
        cx: &mut TestAppContext,
        act: impl FnOnce(&mut Window, &mut App) -> T,
    ) -> T {
        cx.update_window(self.window, |_, window, cx| act(window, cx))
            .unwrap()
    }

    pub fn press(&self, key: &str, cx: &mut TestAppContext) {
        self.on(cx, |window, cx| window.press(key, cx));
        self.settle(cx);
    }

    pub fn input(&self, text: &str, cx: &mut TestAppContext) {
        self.on(cx, |window, cx| window.input(text, cx));
        self.settle(cx);
    }

    pub fn click(&self, id: impl Into<gpui_kit::ElementId>, cx: &mut TestAppContext) {
        let id = id.into();
        self.on(cx, |window, cx| window.click(id, cx));
        self.settle(cx);
    }

    pub fn has_dialog(&self, cx: &mut TestAppContext) -> bool {
        use gpui_kit::component::WindowExt as _;
        self.on(cx, |window, cx| window.has_active_dialog(cx))
    }

    /// The payloads sent to `method`, in order.
    pub fn sent(&self, method: &str) -> Vec<Value> {
        let calls = self.calls.lock().unwrap();
        let named = calls.iter().filter(|(_, name, _)| name == method);
        named.map(|(_, _, payload)| payload.clone()).collect()
    }

    /// The environments asked for `method`, in order.
    pub fn asked_of(&self, method: &str) -> Vec<String> {
        let calls = self.calls.lock().unwrap();
        let named = calls.iter().filter(|(_, name, _)| name == method);
        named.map(|(id, _, _)| id.clone()).collect()
    }
}
