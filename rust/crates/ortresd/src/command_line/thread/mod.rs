//! Port of `apps/server/src/cli/thread.ts`: it signs in as a short-lived MCP client of the server
//! that runs, as an outside agent does, and ends that session with the command.

use std::io::Read;
use std::sync::Arc;

use ortres_shared::js_text::{js_trim, js_trim_end};
use serde_json::{Map, Value, json};

use self::reading::{finish_run, latest_run_error, read_full_text, read_latest_messages};
use self::results::{
    LAUNCHED, PENDING_ANSWERED, PENDING_QUESTIONS, PENDING_REQUESTS, SENT, THREADS, take_list,
};
use self::tools::{Tools, unreachable};
use super::Failure;
use super::home::{Home, Host, refuse_managed_policy};
use super::parse::Invocation;
use super::running_server::http_client;
use super::sign_in::SignIn;
use super::spec::{self, Check, Flag, Kind, argument, command, flag, group};
use crate::auth::cli_channel::CliCall;
use crate::mcp::acp_commands::ToolSession;
use crate::server_runtime_state::read_live_server_runtime_state;
use crate::shutdown::{STOPPED_CODE, StopRequests};
use crate::without_node::options::DEFAULT_PORT;

mod project;
mod reading;
mod results;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
mod tools;

const TITLE_MAX_LENGTH: usize = 80;

const JSON: Flag = flag("json", Kind::Boolean, "Print JSON instead of text.");
const WAIT: Flag = flag(
    "wait",
    Kind::Boolean,
    "Wait for the agent to finish and print its reply. Exits 1 if the run fails and 2 if it waits for an answer.",
);
const OUTPUT_SCHEMA: Flag = flag(
    "output-schema",
    Kind::Text,
    "File holding a JSON Schema. The agent must return data matching it; --wait --json prints it as `output`.",
);
const MESSAGE: spec::Argument = argument(
    "message",
    Check::Any,
    "Message for the agent, or - to read it from stdin.",
);
const THREAD: spec::Argument = argument("thread", Check::Any, "Thread id.");

const LISTED_PROJECT: Flag = flag(
    "project",
    Kind::Text,
    "Project id or a path inside the project. Defaults to this directory.",
);
const LIST: spec::Command = command(
    "list",
    "List a project's threads, newest first.",
    &[spec::BASE_DIR, LISTED_PROJECT, JSON],
    &[],
);

const PROJECT: spec::Argument = argument(
    "project",
    Check::Any,
    "Project id or a path inside the project, such as .",
);
const TITLE: Flag = flag(
    "title",
    Kind::Text,
    "Thread title. Defaults to the message's first line.",
);
const GENERATE_TITLE: Flag = flag(
    "generate-title",
    Kind::Boolean,
    "Generate the thread's title from the message. Until it's ready, the thread shows --title or the first line.",
);
const PROVIDER: Flag = flag(
    "provider",
    Kind::Text,
    "Provider instance id. Pass with --model.",
);
const MODEL: Flag = flag(
    "model",
    Kind::Text,
    "Model slug. Defaults to the project's default model.",
);
const OPTION: Flag = Flag {
    repeats: true,
    ..flag(
        "option",
        Kind::Text,
        "Model option as id=value (Codex: reasoningEffort=high; Claude: effort=high). Ids depend on the model. Repeat for more. Needs --provider and --model.",
    )
};
const WORKTREE: Flag = flag(
    "worktree",
    Kind::Text,
    "Run in a new git worktree based on this branch, tag, or commit, instead of the project folder.",
);
const BRANCH: Flag = flag("branch", Kind::Text, "Branch name for the new worktree.");
const PROFILE: Flag = flag(
    "profile",
    Kind::Text,
    "Agent profile id to start the thread as. t3_agent_profiles lists them.",
);
const START: spec::Command = command(
    "start",
    "Start a thread in a project and print its id.",
    &[
        spec::BASE_DIR,
        TITLE,
        GENERATE_TITLE,
        PROVIDER,
        MODEL,
        OPTION,
        WORKTREE,
        BRANCH,
        PROFILE,
        OUTPUT_SCHEMA,
        WAIT,
        JSON,
    ],
    &[PROJECT, MESSAGE],
);
const SEND: spec::Command = command(
    "send",
    "Send a message to a thread. A busy thread gets it as its next turn; nothing is interrupted.",
    &[spec::BASE_DIR, OUTPUT_SCHEMA, WAIT, JSON],
    &[THREAD, MESSAGE],
);
const MESSAGES: Flag = flag(
    "messages",
    Kind::Integer,
    "How many of the latest messages to print.",
);
const SHOW: spec::Command = command(
    "show",
    "Show a thread's state and its latest messages.",
    &[spec::BASE_DIR, MESSAGES, JSON],
    &[THREAD],
);
pub const COMMAND: spec::Command = group(
    "thread",
    "Start, message, and read threads on the running server.",
    &[LIST, START, SEND, SHOW],
);

/// Why a command ended without doing all it was asked to.
#[derive(Debug)]
pub enum Stop {
    /// What a script expects can happen: one line on stderr.
    Told {
        code: i32,
        message: String,
    },
    /// By Ctrl-C, which needs no words.
    Asked,
    Failed(Failure),
}

impl Stop {
    fn told(message: String) -> Self {
        Self::Told { code: 1, message }
    }
}

impl From<Failure> for Stop {
    fn from(failure: Failure) -> Self {
        Self::Failed(failure)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum To {
    Stdout,
    Stderr,
}

type Say<'a> = &'a dyn Fn(To, &str);

fn text<'a>(value: &'a Value, name: &str) -> &'a str {
    value[name].as_str().unwrap_or_default()
}

/// What a command line asks for, once everything that needs no server was checked.
enum Job {
    List {
        project: String,
    },
    Start {
        project: String,
        /// Of `t3_thread_launch`, without the project.
        launch: Map<String, Value>,
    },
    Send {
        thread_id: String,
        message: String,
        output_schema: Option<Value>,
    },
    Show {
        thread_id: String,
        messages: i64,
    },
}

fn thread_id(given: &str) -> Result<String, Stop> {
    let id = js_trim(given);
    if id.is_empty() {
        return Err(Stop::told(format!("'{given}' is not a thread id.")));
    }
    Ok(id.to_owned())
}

/// `readMessageArgument`.
fn message(given: &str, stdin: &mut dyn Read) -> Result<String, Stop> {
    let message = if given == "-" {
        let mut read = Vec::new();
        stdin
            .read_to_end(&mut read)
            .map_err(|error| Failure::from(error.to_string()))?;
        let read = String::from_utf8_lossy(&read);
        read.strip_prefix('\u{feff}').unwrap_or(&read).to_owned()
    } else {
        given.to_owned()
    };
    if js_trim(&message).is_empty() {
        return Err(Stop::told("The message is empty.".to_owned()));
    }
    Ok(message)
}

fn output_schema(invocation: &Invocation, host: &Host) -> Result<Option<Value>, Stop> {
    let Some(path) = invocation.flag("output-schema") else {
        return Ok(None);
    };
    let read = std::fs::read(host.resolve(path)).ok();
    let schema = read.and_then(|read| serde_json::from_slice::<Value>(&read).ok());
    match schema.filter(Value::is_object) {
        Some(schema) => Ok(Some(schema)),
        None => Err(Stop::told(format!(
            "{path} does not hold a JSON Schema object."
        ))),
    }
}

/// `launchWorkspaceStrategy`.
fn workspace_strategy(invocation: &Invocation) -> Result<Option<Value>, Stop> {
    let branch = invocation.flag("branch");
    let Some(base_ref) = invocation.flag("worktree") else {
        return match branch {
            Some(_) => Err(Stop::told(
                "--branch needs --worktree <base-ref>.".to_owned(),
            )),
            None => Ok(None),
        };
    };
    let mut strategy = json!({ "type": "worktree", "baseRef": base_ref });
    if let Some(branch) = branch {
        strategy["branch"] = json!(branch);
    }
    Ok(Some(strategy))
}

/// `launchModelSelection`. `true` and `false` become booleans, as a boolean option takes nothing
/// else.
fn model_selection(invocation: &Invocation) -> Result<Option<Value>, Stop> {
    let given = invocation.all("option");
    let (provider, model) = match (invocation.flag("provider"), invocation.flag("model")) {
        (Some(provider), Some(model)) => (provider, model),
        (None, None) if given.is_empty() => return Ok(None),
        (None, None) => {
            let needed = "--option needs --provider and --model.";
            return Err(Stop::told(needed.to_owned()));
        }
        _ => {
            let needed = "--provider and --model go together.";
            return Err(Stop::told(needed.to_owned()));
        }
    };
    let mut options: Vec<Value> = Vec::new();
    for entry in given {
        let (id, value) = entry.split_once('=').unwrap_or_default();
        let (id, value) = (js_trim(id), js_trim(value));
        if id.is_empty() || value.is_empty() {
            return Err(Stop::told(format!("--option '{entry}' is not id=value.")));
        }
        if options.iter().any(|option| option["id"] == id) {
            return Err(Stop::told(format!(
                "--option {id} is given more than once."
            )));
        }
        let value = match value {
            "true" => json!(true),
            "false" => json!(false),
            value => json!(value),
        };
        options.push(json!({ "id": id, "value": value }));
    }
    let mut selection = json!({ "instanceId": provider, "model": model });
    if !options.is_empty() {
        selection["options"] = json!(options);
    }
    Ok(Some(selection))
}

/// `titleFromMessage`.
fn title_from_message(message: &str) -> String {
    let line = js_trim(message).split('\n').next().unwrap_or_default();
    let line = js_trim(line);
    if line.encode_utf16().count() <= TITLE_MAX_LENGTH {
        return line.to_owned();
    }
    let mut length = 0;
    let kept = line.chars().take_while(|character| {
        length += character.len_utf16();
        length < TITLE_MAX_LENGTH
    });
    format!("{}…", js_trim_end(&kept.collect::<String>()))
}

fn option_display(option: &Value) -> Option<&str> {
    option
        .get("label")
        .and_then(Value::as_str)
        .or_else(|| option.get("value").and_then(Value::as_str))
}

fn option_answer(option: &Value) -> Option<&str> {
    option
        .get("value")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .or_else(|| option.get("label").and_then(Value::as_str))
}

fn find_option<'a>(options: &'a [Value], name: &str) -> Option<&'a Value> {
    let name = js_trim(name).to_lowercase();
    if name.is_empty() {
        return None;
    }
    options.iter().find(|option| {
        ["label", "value"].iter().any(|key| {
            option
                .get(*key)
                .and_then(Value::as_str)
                .is_some_and(|value| js_trim(value).to_lowercase() == name)
        })
    })
}

fn question_answer(question: &Value, message: &str) -> Result<Value, Stop> {
    let options: Vec<Value> = question["options"].as_array().cloned().unwrap_or_default();
    if !options.is_empty() {
        if question["multiSelect"] == true {
            let parts: Vec<&str> = message
                .split([',', '\n'])
                .flat_map(|part| part.split(" and "))
                .map(js_trim)
                .filter(|part| !part.is_empty())
                .collect();
            let answers: Option<Vec<String>> = parts
                .iter()
                .map(|part| {
                    find_option(&options, part)
                        .and_then(option_answer)
                        .map(str::to_owned)
                })
                .collect();
            if let Some(answers) = answers.filter(|answers| !answers.is_empty()) {
                return Ok(json!(answers));
            }
            let words: Vec<&str> = message.split_whitespace().collect();
            if words.len() > 1 {
                let answers: Option<Vec<String>> = words
                    .iter()
                    .map(|word| {
                        find_option(&options, word)
                            .and_then(option_answer)
                            .map(str::to_owned)
                    })
                    .collect();
                if let Some(answers) = answers {
                    return Ok(json!(answers));
                }
            }
        } else if let Some(option) = find_option(&options, message) {
            return Ok(json!(option_answer(option).unwrap_or_default()));
        }
        if question["allowCustomAnswer"] == false {
            let names: Vec<&str> = options.iter().filter_map(option_display).collect();
            return Err(Stop::told(format!(
                "The answer must be one of: {}.",
                names.join(", ")
            )));
        }
    }
    Ok(json!(message))
}

async fn pending_request_ids(tools: &Tools, thread_id: &str) -> Result<Vec<String>, Stop> {
    let listed = tools
        .call(
            "t3_pending_request",
            json!({ "action": "list", "threadId": thread_id }),
            &PENDING_REQUESTS,
        )
        .await?;
    Ok(listed["requestIds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect())
}

/// A question blocks the run's messages, so the message answers it instead of queueing behind it.
async fn answer_pending_question(
    tools: &Tools,
    thread_id: &str,
    message: &str,
) -> Result<Option<String>, Stop> {
    let request_ids = pending_request_ids(tools, thread_id).await?;
    let Some(request_id) = request_ids.first() else {
        return Ok(None);
    };
    if request_ids.len() > 1 {
        return Err(Stop::told(format!(
            "Thread {thread_id} is waiting on {} questions. Answer them in Ortres.",
            request_ids.len()
        )));
    }
    let request = tools
        .call(
            "t3_pending_request",
            json!({
                "action": "read",
                "threadId": thread_id,
                "requestId": request_id,
            }),
            &PENDING_QUESTIONS,
        )
        .await?;
    let questions: Vec<Value> = request["questions"].as_array().cloned().unwrap_or_default();
    if questions.len() != 1 {
        return Err(Stop::told(format!(
            "Thread {thread_id} is waiting on {} questions. Answer them in Ortres.",
            questions.len()
        )));
    }
    let question = &questions[0];
    let answer = question_answer(question, message)?;
    let mut answers = Map::new();
    answers.insert(text(question, "id").to_owned(), answer);
    tools
        .call(
            "t3_pending_request",
            json!({
                "action": "respond",
                "threadId": thread_id,
                "requestId": request_id,
                "answers": Value::Object(answers),
            }),
            &PENDING_ANSWERED,
        )
        .await?;
    Ok(Some(request_id.clone()))
}

async fn pending_questions(tools: &Tools, thread_id: &str) -> Result<Vec<Value>, Stop> {
    let request_ids = pending_request_ids(tools, thread_id).await?;
    let mut requests = Vec::new();
    for request_id in request_ids {
        let request = tools
            .call(
                "t3_pending_request",
                json!({
                    "action": "read",
                    "threadId": thread_id,
                    "requestId": request_id,
                }),
                &PENDING_QUESTIONS,
            )
            .await?;
        requests.push(request);
    }
    Ok(requests)
}

impl Job {
    fn read(invocation: &Invocation, host: &Host, stdin: &mut dyn Read) -> Result<Self, Stop> {
        let argument = |index| invocation.argument(index);
        Ok(match invocation.path[..] {
            ["thread", "list"] => Self::List {
                project: invocation.flag("project").unwrap_or(".").to_owned(),
            },
            ["thread", "start"] => {
                let message = message(argument(1), stdin)?;
                let schema = output_schema(invocation, host)?;
                let strategy = workspace_strategy(invocation)?;
                let selection = model_selection(invocation)?;
                let title = match invocation.flag("title") {
                    Some(title) => js_trim(title).to_owned(),
                    None => title_from_message(&message),
                };
                if title.is_empty() {
                    return Err(Stop::told("The title is empty.".to_owned()));
                }
                let mut launch = Map::new();
                launch.insert("title".to_owned(), json!(title));
                if invocation.is_on("generate-title") {
                    launch.insert("generateTitle".to_owned(), json!(true));
                }
                launch.insert("message".to_owned(), json!(message));
                let profile = invocation.flag("profile").map(|profile| json!(profile));
                for (name, value) in [
                    ("outputSchema", schema),
                    ("workspaceStrategy", strategy),
                    ("modelSelection", selection),
                    ("agentProfile", profile),
                ] {
                    launch.extend(value.map(|value| (name.to_owned(), value)));
                }
                Self::Start {
                    project: argument(0).to_owned(),
                    launch,
                }
            }
            ["thread", "send"] => Self::Send {
                thread_id: thread_id(argument(0))?,
                message: message(argument(1), stdin)?,
                output_schema: output_schema(invocation, host)?,
            },
            _ => Self::Show {
                thread_id: thread_id(argument(0))?,
                // The parser took it for a whole number.
                messages: invocation
                    .flag("messages")
                    .and_then(|messages| messages.parse::<f64>().ok())
                    .map_or(10, |messages| messages as i64),
            },
        })
    }
}

struct Command<'a> {
    host: &'a Host,
    is_json: bool,
    waits: bool,
    say: Say<'a>,
}

impl Command<'_> {
    fn print(&self, line: &str) {
        (self.say)(To::Stdout, line);
    }

    async fn run(&self, tools: &Tools, job: Job) -> Result<(), Stop> {
        match job {
            Job::List { project } => self.list(tools, &project).await,
            Job::Start { project, launch } => self.start(tools, &project, launch).await,
            Job::Send {
                thread_id,
                message,
                output_schema,
            } => self.send(tools, &thread_id, message, output_schema).await,
            Job::Show {
                thread_id,
                messages,
            } => self.show(tools, &thread_id, messages).await,
        }
    }

    async fn list(&self, tools: &Tools, project: &str) -> Result<(), Stop> {
        let projects = tools.projects().await?;
        let project = project::resolve(&projects, project, self.host).await?;
        let mut threads = Vec::new();
        let mut cursor = json!(0);
        while !cursor.is_null() {
            let asked = json!({
                "projectId": project["id"],
                "includeSubagents": true,
                "limit": 100,
                "cursor": cursor,
            });
            let mut page = tools.call("t3_thread_list", asked, &THREADS).await?;
            let listed = take_list(&mut page, "threads").into_iter();
            threads.extend(listed.filter(|thread| thread["relationshipToParent"] != "subagent"));
            cursor = page["nextCursor"].take();
        }
        if self.is_json {
            self.print(&Value::Array(threads).to_string());
            return Ok(());
        }
        for thread in &threads {
            let status = if thread["waitingForInput"] == true {
                "needs input"
            } else {
                text(thread, "status")
            };
            self.print(&format!(
                "{}  {:11}  {}",
                text(thread, "threadId"),
                status,
                text(thread, "title")
            ));
        }
        Ok(())
    }

    async fn start(
        &self,
        tools: &Tools,
        project: &str,
        launch: Map<String, Value>,
    ) -> Result<(), Stop> {
        let projects = tools.projects().await?;
        let project = project::resolve(&projects, project, self.host).await?;
        let mut arguments = Map::new();
        arguments.insert("projectId".to_owned(), project["id"].clone());
        arguments.extend(launch);
        let arguments = Value::Object(arguments);
        let launched = tools.call("t3_thread_launch", arguments, &LAUNCHED).await?;
        let thread_id = text(&launched, "threadId");
        if let Some(run_id) = launched["runId"].as_str().filter(|_| self.waits) {
            if !self.is_json {
                (self.say)(To::Stderr, &format!("Thread {thread_id}"));
            }
            return self.finish(tools, thread_id, run_id, true).await;
        }
        if self.is_json {
            self.print(&launched.to_string());
        } else {
            self.print(thread_id);
        }
        Ok(())
    }

    async fn send(
        &self,
        tools: &Tools,
        thread_id: &str,
        message: String,
        output_schema: Option<Value>,
    ) -> Result<(), Stop> {
        // Work that already runs is not this message's to wait for.
        let follow_wakes = self.waits && reading::thread_is_idle(tools, thread_id).await?;
        let answered = answer_pending_question(tools, thread_id, &message).await?;
        if let Some(request_id) = answered {
            if self.waits {
                let thread = reading::read_state(tools, thread_id).await?;
                let run_id = thread["activeRunId"]
                    .as_str()
                    .or_else(|| thread["latestRunId"].as_str());
                if let Some(run_id) = run_id {
                    return self.finish(tools, thread_id, run_id, follow_wakes).await;
                }
            }
            if self.is_json {
                self.print(
                    &json!({
                        "threadId": thread_id,
                        "requestId": request_id,
                        "delivery": "answered",
                    })
                    .to_string(),
                );
            } else {
                self.print("Answered.");
            }
            return Ok(());
        }
        let mut arguments = json!({ "threadId": thread_id, "message": message, "mode": "queue" });
        if let Some(schema) = output_schema {
            arguments["outputSchema"] = schema;
        }
        let sent = tools.call("t3_thread_send", arguments, &SENT).await?;
        if self.waits {
            let run_id = text(&sent, "runId");
            return self.finish(tools, thread_id, run_id, follow_wakes).await;
        }
        if self.is_json {
            self.print(&sent.to_string());
        } else if sent["delivery"] == "queued" {
            self.print("Queued.");
        } else {
            self.print("Sent.");
        }
        Ok(())
    }

    /// With `--json` the result always reaches stdout, so a script keeps the id of a failed run.
    async fn finish(
        &self,
        tools: &Tools,
        thread_id: &str,
        run_id: &str,
        follow_wakes: bool,
    ) -> Result<(), Stop> {
        let finished = finish_run(tools, thread_id, run_id, self.is_json, follow_wakes).await?;
        if let Some(printed) = &finished.printed {
            self.print(printed);
        }
        finished.stop.map_or(Ok(()), Err)
    }

    async fn show(&self, tools: &Tools, thread_id: &str, count: i64) -> Result<(), Stop> {
        let (thread, latest) = read_latest_messages(tools, thread_id, count).await?;
        let mut messages = Vec::new();
        for item in &latest {
            let full = read_full_text(tools, thread_id, item).await?;
            let role = if item["type"] == "assistant_message" {
                "assistant"
            } else if item["createdBy"] == "system" {
                "system"
            } else {
                "user"
            };
            messages.push((role, &item["runId"], full));
        }
        let error = latest_run_error(tools, &thread).await?;
        let waiting = thread["pendingRequestCount"].as_i64().unwrap_or_default();
        let pending = if waiting > 0 && text(&thread, "status") != "failed" {
            pending_questions(tools, thread_id).await?
        } else {
            Vec::new()
        };
        if self.is_json {
            let messages = messages
                .iter()
                .map(|(role, run_id, text)| json!({ "role": role, "runId": run_id, "text": text }));
            let messages: Vec<_> = messages.collect();
            let mut shown = Map::new();
            shown.insert("thread".to_owned(), thread);
            shown.insert("messages".to_owned(), Value::Array(messages));
            shown.insert("error".to_owned(), json!(error));
            if !pending.is_empty() {
                shown.insert("pendingRequests".to_owned(), Value::Array(pending));
            }
            self.print(&Value::Object(shown).to_string());
            return Ok(());
        }
        self.print(text(&thread, "title"));
        self.print(&format!(
            "{}  {}  {}/{}",
            text(&thread, "threadId"),
            text(&thread, "status"),
            text(&thread, "providerInstanceId"),
            text(&thread, "model")
        ));
        if let Some(worktree) = thread["worktreePath"].as_str() {
            let branch = thread["branch"].as_str().unwrap_or("(no branch)");
            self.print(&format!("{branch}  {worktree}"));
        }
        if waiting > 0 {
            self.print(&format!("Waiting for {waiting} answer(s)."));
        }
        for request in &pending {
            for question in request["questions"].as_array().into_iter().flatten() {
                let prompt = question["question"]
                    .as_str()
                    .or_else(|| question["header"].as_str())
                    .unwrap_or_default();
                if !prompt.is_empty() {
                    self.print(&format!("Question: {prompt}"));
                }
                for option in question["options"].as_array().into_iter().flatten() {
                    if let Some(label) = option_display(option) {
                        self.print(&format!("  - {label}"));
                    }
                }
            }
        }
        if let Some(error) = error {
            self.print(&format!("Error: {error}"));
        }
        for (role, _, text) in &messages {
            self.print(&format!("\n[{role}]\n{text}"));
        }
        Ok(())
    }
}

async fn work(
    session: &Arc<ToolSession>,
    origin: &str,
    command: &Command<'_>,
    job: Job,
) -> Result<(), Stop> {
    if let Err(error) = session.open("t3-thread-cli").await {
        return Err(unreachable(origin, &error));
    }
    let tools = Tools::of(session, origin);
    command.run(&tools, job).await
}

/// The lifetime of the session bounds one that this cannot end.
async fn end(session: &ToolSession, sign_in: &SignIn<'_>, session_id: String) {
    session.end().await;
    let _ = sign_in.call(CliCall::RevokeSession { session_id }).await;
}

/// `withThreadTools`.
async fn with_server(home: &Home, command: &Command<'_>, job: Job) -> Result<(), Stop> {
    let Some(state) = read_live_server_runtime_state(&home.runtime_state()) else {
        return Err(Stop::told(format!(
            "No running Ortres server uses {}. Start Ortres, then retry.",
            home.base_dir.display()
        )));
    };
    let origin = state.origin;
    let http = http_client(home, &origin).map_err(Failure::from)?;
    // Before the session, which a stopped command must not leave behind.
    let stops = StopRequests::new();
    let mut stops = stops.map_err(|error| Failure::from(error.to_string()))?;
    let sign_in = SignIn::open(home, DEFAULT_PORT).await?;
    // It has the rights of this machine's owner. A new thread still starts in the default mode of
    // its project.
    let label = "t3 thread cli".to_owned();
    let issued = sign_in
        .call(CliCall::IssueMcpClientSession { label })
        .await?;
    let session = Arc::new(ToolSession::new(
        http,
        format!("{}/mcp", origin.trim_end_matches('/')),
        format!("Bearer {}", text(&issued, "token")),
    ));
    let session_id = text(&issued, "sessionId").to_owned();
    let done = tokio::select! {
        done = work(&session, &origin, command, job) => done,
        () = stops.next() => Err(Stop::Asked),
    };
    tokio::select! {
        () = end(&session, &sign_in, session_id) => {}
        () = stops.next() => {}
    }
    done
}

async fn answer(
    invocation: &Invocation,
    host: &Host,
    stdin: &mut dyn Read,
    say: Say<'_>,
) -> Result<(), Stop> {
    let job = Job::read(invocation, host, stdin)?;
    let home = Home::find(host, invocation.flag("base-dir"))?;
    let command = Command {
        host,
        is_json: invocation.is_on("json"),
        waits: invocation.is_on("wait"),
        say,
    };
    with_server(&home, &command, job).await
}

/// Returns the exit code.
pub async fn run(invocation: &Invocation, host: &Host) -> Result<i32, Failure> {
    refuse_managed_policy().await?;
    let say = |to: To, line: &str| match to {
        To::Stdout => println!("{line}"),
        To::Stderr => eprintln!("{line}"),
    };
    match answer(invocation, host, &mut std::io::stdin(), &say).await {
        Ok(()) => Ok(0),
        Err(Stop::Told { code, message }) => {
            eprintln!("{message}");
            Ok(code)
        }
        Err(Stop::Asked) => Ok(STOPPED_CODE),
        Err(Stop::Failed(failure)) => Err(failure),
    }
}
