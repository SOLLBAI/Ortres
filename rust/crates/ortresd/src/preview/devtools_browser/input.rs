//! `page.mouse` and `page.keyboard`, with Chrome's intercepted drags.

use std::collections::HashSet;
use std::sync::Mutex;

use futures::FutureExt as _;
use futures::future::{BoxFuture, join_all, try_join_all};
use serde_json::{Value, json};
use tokio::sync::watch;

use super::connection::CallError;
use super::frames::{World, WorldName};
use super::page::Page;
use super::{TABLES, js_error, lock};
use crate::preview::server_browser_page::Error;

type Sent = BoxFuture<'static, Result<Value, CallError>>;

const SHIFT: u8 = 8;
const KEYPAD: u64 = 3;

pub(super) struct Input {
    state: Mutex<InputState>,
    /// The data of a drag Chrome handed over instead of starting it.
    pub(super) drag_intercepted: watch::Sender<Option<Value>>,
}

impl Default for Input {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            drag_intercepted: watch::Sender::new(None),
        }
    }
}

#[derive(Default)]
struct InputState {
    modifiers: u8,
    keys: HashSet<String>,
    x: f64,
    y: f64,
    /// The button that went down last and is not up yet.
    button: Option<&'static str>,
    buttons: u8,
    drag: Option<Value>,
}

struct Key {
    key: String,
    code: String,
    key_code: u64,
    text: String,
    location: u64,
}

fn modifier(key: &str) -> Option<u8> {
    Some(match key {
        "Alt" => 1,
        "Control" => 2,
        "Meta" => 4,
        "Shift" => SHIFT,
        _ => return None,
    })
}

fn button_mask(button: &str) -> u8 {
    match button {
        "right" => 2,
        "middle" => 4,
        "back" => 8,
        "forward" => 16,
        _ => 1,
    }
}

/// `press`'s keys: "+" separates them, and is one itself where a key must be.
pub(super) fn split_keys(keys: &str) -> Vec<String> {
    let mut split = Vec::new();
    let mut key = String::new();
    for character in keys.chars() {
        if character == '+' && !key.is_empty() {
            split.push(std::mem::take(&mut key));
        } else {
            key.push(character);
        }
    }
    split.push(key);
    split
}

/// `_keyDescriptionForString`.
fn describe(name: &str, modifiers: u8) -> Result<Key, Error> {
    let name = match name {
        "ControlOrMeta" if cfg!(target_os = "macos") => "Meta",
        "ControlOrMeta" => "Control",
        name => name,
    };
    let known = TABLES["keys"].get(name);
    let known = known.ok_or_else(|| js_error(format!("Unknown key: \"{name}\"")))?;
    let shifted = known.get("shifted").filter(|_| modifiers & SHIFT != 0);
    let known = shifted.unwrap_or(known);
    let text = |field: &str| known[field].as_str().unwrap_or_default().to_owned();
    Ok(Key {
        key: text("key"),
        code: text("code"),
        key_code: known["keyCode"].as_u64().unwrap_or_default(),
        text: if modifiers & !SHIFT == 0 {
            text("text")
        } else {
            String::new()
        },
        location: known["location"].as_u64().unwrap_or_default(),
    })
}

/// The Mac's editing commands of a shortcut, which Chrome does not run by itself there.
fn commands(code: &str, modifiers: u8) -> Value {
    if !cfg!(target_os = "macos") {
        return json!([]);
    }
    let mut shortcut: Vec<&str> = ["Shift", "Control", "Alt", "Meta"]
        .into_iter()
        .filter(|name| modifier(name).is_some_and(|mask| modifiers & mask != 0))
        .collect();
    shortcut.push(code);
    let commands = TABLES["macEditingCommands"].get(shortcut.join("+"));
    commands.cloned().unwrap_or_else(|| json!([]))
}

const START_DRAG_WATCH: &str = r#"(() => {
  let didStartDrag = Promise.resolve(false);
  let dragEvent = null;
  const dragListener = (event) => dragEvent = event;
  const mouseListener = () => {
    didStartDrag = new Promise((callback) => {
      window.addEventListener("dragstart", dragListener, { once: true, capture: true });
      setTimeout(() => callback(dragEvent ? !dragEvent.defaultPrevented : false), 0);
    });
  };
  window.addEventListener("mousemove", mouseListener, { once: true, capture: true });
  window.__cleanupDrag = async () => {
    const val = await didStartDrag;
    window.removeEventListener("mousemove", mouseListener, { capture: true });
    window.removeEventListener("dragstart", dragListener, { capture: true });
    delete window.__cleanupDrag;
    return val;
  };
})()"#;

const STOP_DRAG_WATCH: &str = "window.__cleanupDrag?.()";

impl Page {
    fn send_input(&self, event: &str, params: Value) -> Sent {
        self.session.call(&format!("Input.{event}"), params)
    }

    pub(super) async fn insert_text(&self, text: &str) -> Result<(), Error> {
        self.send_input("insertText", json!({ "text": text }))
            .await?;
        Ok(())
    }

    async fn key_down(&self, name: &str) -> Result<(), Error> {
        let (key, modifiers, repeats) = {
            let mut state = lock(&self.input.state);
            let key = describe(name, state.modifiers)?;
            let repeats = !state.keys.insert(key.code.clone());
            state.modifiers |= modifier(&key.key).unwrap_or_default();
            (key, state.modifiers, repeats)
        };
        if key.code == "Escape" && self.cancel_drag().await? {
            return Ok(());
        }
        let kind = if key.text.is_empty() {
            "rawKeyDown"
        } else {
            "keyDown"
        };
        let params = json!({
            "type": kind,
            "modifiers": modifiers,
            "windowsVirtualKeyCode": key.key_code,
            "code": key.code,
            "commands": commands(&key.code, modifiers),
            "key": key.key,
            "text": key.text,
            "unmodifiedText": key.text,
            "autoRepeat": repeats,
            "location": key.location,
            "isKeypad": key.location == KEYPAD,
        });
        self.send_input("dispatchKeyEvent", params).await?;
        Ok(())
    }

    async fn key_up(&self, name: &str) -> Result<(), Error> {
        let (key, modifiers) = {
            let mut state = lock(&self.input.state);
            let key = describe(name, state.modifiers)?;
            state.modifiers &= !modifier(&key.key).unwrap_or_default();
            state.keys.remove(&key.code);
            (key, state.modifiers)
        };
        let params = json!({
            "type": "keyUp",
            "modifiers": modifiers,
            "key": key.key,
            "windowsVirtualKeyCode": key.key_code,
            "code": key.code,
            "location": key.location,
            "isKeypad": key.location == KEYPAD,
        });
        self.send_input("dispatchKeyEvent", params).await?;
        Ok(())
    }

    /// `keyboard.press`.
    pub(super) async fn press_keys(&self, keys: &str) -> Result<(), Error> {
        let keys = split_keys(keys);
        for key in &keys {
            self.key_down(key).await?;
        }
        for key in keys.iter().rev() {
            self.key_up(key).await?;
        }
        Ok(())
    }

    /// `keyboard.type`: keys the layout has are pressed, other characters come as text.
    pub(super) async fn type_keys(&self, text: &str) -> Result<(), Error> {
        let mut buffer = [0; 4];
        for character in text.chars() {
            let character: &str = character.encode_utf8(&mut buffer);
            if TABLES["keys"].get(character).is_some() {
                self.key_down(character).await?;
                self.key_up(character).await?;
            } else {
                self.insert_text(character).await?;
            }
        }
        Ok(())
    }

    fn mouse_event(&self, kind: &str, x: f64, y: f64, button: &str, click_count: u64) -> Sent {
        let (modifiers, buttons) = {
            let state = lock(&self.input.state);
            (state.modifiers, state.buttons)
        };
        let mut params = json!({
            "type": kind,
            "button": button,
            "buttons": buttons,
            "x": x,
            "y": y,
            "modifiers": modifiers,
        });
        if kind != "mouseMoved" {
            params["clickCount"] = click_count.into();
        }
        if kind != "mouseReleased" {
            params["force"] = json!(if buttons == 0 { 0.0 } else { 0.5 });
        }
        self.send_input("dispatchMouseEvent", params)
    }

    fn send_down(&self, button: &'static str, click_count: u64) -> Sent {
        let (x, y) = {
            let mut state = lock(&self.input.state);
            state.button = Some(button);
            state.buttons |= button_mask(button);
            if state.drag.is_some() {
                return async { Ok(Value::Null) }.boxed();
            }
            (state.x, state.y)
        };
        self.mouse_event("mousePressed", x, y, button, click_count)
    }

    fn send_up(&self, button: &'static str, click_count: u64) -> Sent {
        let (x, y, drag) = {
            let mut state = lock(&self.input.state);
            state.button = None;
            state.buttons &= !button_mask(button);
            (state.x, state.y, state.drag.take())
        };
        match drag {
            Some(data) => self.drag_event("drop", x, y, &data),
            None => self.mouse_event("mouseReleased", x, y, button, click_count),
        }
    }

    pub(super) async fn mouse_down(&self) -> Result<(), Error> {
        self.send_down("left", 1).await?;
        Ok(())
    }

    pub(super) async fn mouse_up(&self) -> Result<(), Error> {
        self.send_up("left", 1).await?;
        Ok(())
    }

    /// `mouse.click`: the whole click goes out at once.
    pub(super) async fn mouse_click(
        &self,
        (x, y): (f64, f64),
        button: &'static str,
        click_count: u64,
    ) -> Result<(), Error> {
        let held = {
            let mut state = lock(&self.input.state);
            (state.x, state.y) = (x, y);
            state.button
        };
        let mut sent = vec![self.mouse_event("mouseMoved", x, y, held.unwrap_or("none"), 0)];
        for count in 1..=click_count {
            sent.push(self.send_down(button, count));
            sent.push(self.send_up(button, count));
        }
        try_join_all(sent).await?;
        Ok(())
    }

    /// `mouse.move`.
    pub(super) async fn mouse_move(&self, (x, y): (f64, f64), steps: u32) -> Result<(), Error> {
        let (from_x, from_y, button) = {
            let mut state = lock(&self.input.state);
            let from = (state.x, state.y, state.button);
            (state.x, state.y) = (x, y);
            from
        };
        for step in 1..=steps {
            let part = f64::from(step) / f64::from(steps);
            let (x, y) = (from_x + (x - from_x) * part, from_y + (y - from_y) * part);
            self.move_once(x, y, button).await?;
        }
        Ok(())
    }

    /// `interceptDragCausedByMove`: Chrome would run a drag of its own, which no command ends, so
    /// it hands the drag over and the page gets its events from here.
    async fn move_once(&self, x: f64, y: f64, button: Option<&str>) -> Result<(), Error> {
        let drag = lock(&self.input.state).drag.clone();
        if let Some(data) = drag {
            self.drag_event("dragOver", x, y, &data).await?;
            return Ok(());
        }
        let moved = || self.mouse_event("mouseMoved", x, y, button.unwrap_or("none"), 0);
        if button != Some("left") {
            moved().await?;
            return Ok(());
        }
        self.watch_drags(START_DRAG_WATCH).await;
        let mut intercepted = self.input.drag_intercepted.subscribe();
        self.input.drag_intercepted.send_replace(None);
        let intercept =
            |enabled: bool| self.send_input("setInterceptDrags", json!({ "enabled": enabled }));
        let moved = async {
            intercept(true).await?;
            moved().await
        }
        .await;
        let started = self.watch_drags(STOP_DRAG_WATCH).await;
        let stopped = intercept(false).await;
        moved?;
        stopped?;
        if !started {
            return Ok(());
        }
        let data = intercepted.wait_for(Option::is_some).await;
        let data = data.ok().and_then(|data| (*data).clone());
        if let Some(data) = data {
            lock(&self.input.state).drag = Some(data.clone());
            self.drag_event("dragEnter", x, y, &data).await?;
        }
        Ok(())
    }

    /// Runs `script` in every frame that has a document, and tells whether any said `true`.
    async fn watch_drags(&self, script: &str) -> bool {
        let worlds: Vec<World> = {
            let state = lock(&self.state);
            let frames = state.frames.values();
            frames
                .filter_map(|frame| frame.world(WorldName::Utility).cloned())
                .collect()
        };
        let mut opened = self.dialogs_opened.subscribe();
        let answers = worlds.iter().map(|world| {
            let params = json!({
                "expression": script,
                "contextId": world.context_id,
                "returnByValue": true,
                "awaitPromise": true,
            });
            world.session.call("Runtime.evaluate", params)
        });
        tokio::select! {
            answers = join_all(answers) => answers
                .iter()
                .any(|answer| answer.as_ref().is_ok_and(|answer| answer["result"]["value"] == true)),
            // A page that shows a dialog answers nothing until it is closed.
            _ = opened.changed() => false,
        }
    }

    fn drag_event(&self, kind: &str, x: f64, y: f64, data: &Value) -> Sent {
        let modifiers = lock(&self.input.state).modifiers;
        let params = json!({ "type": kind, "x": x, "y": y, "data": data, "modifiers": modifiers });
        self.send_input("dispatchDragEvent", params)
    }

    async fn cancel_drag(&self) -> Result<bool, Error> {
        let (x, y) = {
            let mut state = lock(&self.input.state);
            if state.drag.take().is_none() {
                return Ok(false);
            }
            (state.x, state.y)
        };
        let nothing = json!({ "items": [], "dragOperationsMask": 65535 });
        self.drag_event("dragCancel", x, y, &nothing).await?;
        Ok(true)
    }
}
