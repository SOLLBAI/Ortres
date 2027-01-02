//! Runs code in a page: a caller's in the page's own world, Playwright's in the utility world.

use std::sync::{Arc, LazyLock};

use serde_json::{Value, json};

use super::connection::{CallError, Session};
use super::frames::{FrameHandle, World, WorldName};
use super::js_error;
use super::page::Page;
use crate::preview::server_browser_page::Error;

const INJECTED: &str = include_str!("playwright_injected.js.txt");
const HELPER: &str = include_str!("page_helper.js.txt");
/// `focusTextTarget`: a function of the element to type into, or `null` for the focused one.
pub(super) const FOCUS_TEXT_TARGET: &str = include_str!("focus_text_target.js.txt");

pub(super) const NOT_CONNECTED: &str = "error:notconnected";

const CONTEXT_DESTROYED: &str =
    "Execution context was destroyed, most likely because of a navigation.";

/// Why code in a page gave no answer.
#[derive(Debug)]
pub(super) enum Failure {
    /// Trying again would fail too.
    Fatal(Error),
    /// The document went away meanwhile.
    Lost(Error),
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Fatal(error) | Failure::Lost(error) => error,
        }
    }
}

impl From<CallError> for Failure {
    fn from(error: CallError) -> Self {
        let CallError::Protocol { message, .. } = &error else {
            return Self::Lost(error.into());
        };
        if message.contains("Object reference chain is too long")
            || message.contains("CBOR: stack limit exceeded")
        {
            return Self::Fatal(js_error(
                "Cannot serialize result: object reference chain is too long.",
            ));
        }
        if message.contains("Promise was collected") {
            return Self::Lost(js_error("Resulting promise was garbage collected."));
        }
        Self::Lost(js_error(CONTEXT_DESTROYED))
    }
}

/// The `result` of a `Runtime` answer, or what the code threw.
fn result_of(session: &Session, answer: Result<Value, CallError>) -> Result<Value, Failure> {
    let mut answer = match answer {
        Err(CallError::Protocol { message, .. })
            if message.contains("Object couldn't be returned by value") =>
        {
            return Ok(json!({ "type": "undefined" }));
        }
        answer => answer?,
    };
    let details = &answer["exceptionDetails"];
    if details.is_object() {
        let exception = &details["exception"];
        let message = match (&exception["description"], &exception["value"]) {
            (Value::String(description), _) => description.clone(),
            (_, Value::String(value)) => value.clone(),
            (_, Value::Null) => details["text"].as_str().unwrap_or_default().to_owned(),
            (_, value) => value.to_string(),
        };
        if let Some(object_id) = exception["objectId"].as_str() {
            session.post("Runtime.releaseObject", json!({ "objectId": object_id }));
        }
        return Err(Failure::Fatal(js_error(message)));
    }
    Ok(answer["result"].take())
}

/// `page.evaluate`: `script` is an expression, or a function called with `argument`.
pub(super) async fn evaluate(
    world: &World,
    script: &str,
    argument: Option<Value>,
) -> Result<Value, Error> {
    let script = script.trim().trim_end_matches(';');
    let function = format!(
        "function (argument) {{ const value = ({script}\n); return typeof value === \"function\" ? value(argument) : value; }}"
    );
    let argument = argument.map_or_else(|| json!({}), |value| json!({ "value": value }));
    let answer = world.session.call(
        "Runtime.callFunctionOn",
        json!({
            "functionDeclaration": function,
            "executionContextId": world.context_id,
            "arguments": [argument],
            "returnByValue": true,
            "awaitPromise": true,
            "userGesture": true,
        }),
    );
    let mut result = result_of(&world.session, answer.await)?;
    Ok(result["value"].take())
}

static HELPER_BODY: LazyLock<String> = LazyLock::new(|| {
    let options = json!({
        "isUnderTest": false,
        "sdkLanguage": "javascript",
        "testIdAttributeName": "data-testid",
        "stableRafCount": 1,
        "browserName": "chromium",
        "shouldPrependErrorPrefix": false,
        "isUtilityWorld": true,
        "customEngines": [],
    });
    format!(
        "const module = {{}};\n{INJECTED}\nconst focusTextTarget = {FOCUS_TEXT_TARGET};\n\
         const injected = new (module.exports.InjectedScript())(globalThis, {{ ...{options}, frameSeq }});\n{HELPER}"
    )
});

/// The page-side helper of a world, which `page_helper.js.txt` returns.
async fn helper(world: &World, frame_seq: u64) -> Result<&str, Failure> {
    let make = || async {
        let body = LazyLock::force(&HELPER_BODY);
        let params = json!({
            "expression": format!("(() => {{ const frameSeq = {frame_seq};\n{body}\n}})()"),
            "contextId": world.context_id,
        });
        let made = result_of(
            &world.session,
            world.session.call("Runtime.evaluate", params).await,
        )?;
        let id = made["objectId"].as_str();
        id.map(str::to_owned)
            .ok_or_else(|| Failure::Lost(js_error(CONTEXT_DESTROYED)))
    };
    world.helper.get_or_try_init(make).await.map(String::as_str)
}

fn call_of(helper: &str, method: &str, arguments: Vec<Value>, by_value: bool) -> Value {
    let mut all = vec![value(method)];
    all.extend(arguments);
    json!({
        "functionDeclaration": "function (name, ...args) { return this[name](...args); }",
        "objectId": helper,
        "arguments": all,
        "returnByValue": by_value,
        "awaitPromise": true,
        "userGesture": true,
    })
}

pub(super) fn value(value: impl Into<Value>) -> Value {
    json!({ "value": value.into() })
}

/// The utility world of a frame with its helper.
#[derive(Clone)]
pub(super) struct Scope {
    pub(super) frame: Arc<FrameHandle>,
    pub(super) world: World,
    frame_seq: u64,
}

impl Scope {
    /// Waits while a document loads.
    pub(super) async fn of(page: &Page, frame: &Arc<FrameHandle>) -> Result<Self, Failure> {
        let found = page
            .until(|state| match state.frame(frame) {
                None => Some(Err(js_error("Frame was detached"))),
                Some(data) => {
                    let world = data.world(WorldName::Utility).cloned();
                    world.map(|world| Ok((world, data.seq)))
                }
            })
            .await;
        match found {
            Ok((world, frame_seq)) => Ok(Self {
                frame: Arc::clone(frame),
                world,
                frame_seq,
            }),
            Err(error) if page.is_gone() => Err(Failure::Fatal(error)),
            Err(error) => Err(Failure::Lost(error)),
        }
    }

    async fn call(
        &self,
        method: &str,
        arguments: Vec<Value>,
        by_value: bool,
    ) -> Result<Value, Failure> {
        let helper = helper(&self.world, self.frame_seq).await?;
        let params = call_of(helper, method, arguments, by_value);
        result_of(
            &self.world.session,
            self.world
                .session
                .call("Runtime.callFunctionOn", params)
                .await,
        )
    }

    /// Calls a method of the helper; the arguments are `CallArgument`s.
    pub(super) async fn ask(&self, method: &str, arguments: Vec<Value>) -> Result<Value, Failure> {
        let mut answer = self.call(method, arguments, true).await?;
        Ok(answer["value"].take())
    }

    /// Like `ask`, for an answer that stays in the page. `Err` is an answer that is no object.
    pub(super) async fn hold(
        &self,
        method: &str,
        arguments: Vec<Value>,
    ) -> Result<Result<Held, Value>, Failure> {
        let mut answer = self.call(method, arguments, false).await?;
        Ok(match answer["objectId"].as_str() {
            Some(id) => Ok(Held {
                scope: self.clone(),
                id: id.to_owned(),
            }),
            None => Err(answer["value"].take()),
        })
    }

    pub(super) fn holding(&self, id: &str) -> Held {
        Held {
            scope: self.clone(),
            id: id.to_owned(),
        }
    }
}

/// `JSHandle`: an object of a page's utility world, released when dropped.
pub(super) struct Held {
    pub(super) scope: Scope,
    id: String,
}

impl Held {
    pub(super) fn id(&self) -> &str {
        &self.id
    }

    pub(super) async fn ask(&self, method: &str, arguments: Vec<Value>) -> Result<Value, Failure> {
        self.scope.ask(method, self.first(arguments)).await
    }

    pub(super) async fn hold(
        &self,
        method: &str,
        arguments: Vec<Value>,
    ) -> Result<Result<Self, Value>, Failure> {
        self.scope.hold(method, self.first(arguments)).await
    }

    fn first(&self, arguments: Vec<Value>) -> Vec<Value> {
        let mut all = vec![json!({ "objectId": self.id })];
        all.extend(arguments);
        all
    }

    /// `evaluateInUtility`: a document that went away means the element did.
    pub(super) async fn answer(
        &self,
        method: &str,
        arguments: Vec<Value>,
    ) -> Result<Value, Failure> {
        match self.ask(method, arguments).await {
            Err(Failure::Lost(_)) => Ok(NOT_CONNECTED.into()),
            answer => answer,
        }
    }

    /// Calls `method` without waiting for it.
    pub(super) fn tell(&self, method: &str) {
        let world = &self.scope.world;
        if let Some(helper) = world.helper.get() {
            let params = call_of(helper, method, self.first(Vec::new()), true);
            world.session.post("Runtime.callFunctionOn", params);
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let params = json!({ "objectId": self.id });
        self.scope
            .world
            .session
            .post("Runtime.releaseObject", params);
    }
}
