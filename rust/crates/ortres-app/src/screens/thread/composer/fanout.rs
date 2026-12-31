//! One message to several models, from `useMultipleModelSend.ts`: a background thread for each,
//! in a worktree of its own. The models that fail stay chosen and the message comes back.

use gpui_kit::*;
use ortres_client::store::Row;
use ortres_client::thread_commands::uuid_v4;
use serde_json::{Value, json};

use super::draft::{Notice, Outgoing};
use super::send::{Launch, SendError, Workspace, launch, strategy, upload_all};
use super::state::Composer;
use super::strings as copy;
use crate::data::DataError;

const MAY_HAVE_STARTED: &str =
    "The previous request may have started. Open its thread to check before sending again.";

#[derive(Default)]
struct Outcome {
    started: usize,
    /// The models whose thread did not start.
    failed: Vec<Value>,
    /// Their names, and why each did not.
    errors: Vec<(String, String)>,
    /// What the draft is put back with.
    first: Option<SendError>,
    uncertain: Vec<String>,
}

impl Outcome {
    fn fail(&mut self, model: Value, error: SendError) {
        let name = model["model"].as_str().unwrap_or_default().to_owned();
        self.errors.push((name, error.to_string()));
        self.first.get_or_insert(error);
        self.failed.push(model);
    }
}

/// Every model that failed by name, and each reason once, or per model where they differ.
fn failures(errors: &[(String, String)]) -> (String, String) {
    let names: Vec<&str> = errors.iter().map(|(name, _)| name.as_str()).collect();
    let title = format!("Could not start {}", names.join(", "));
    let same = errors.windows(2).all(|pair| pair[0].1 == pair[1].1);
    let detail = match errors.first() {
        Some((_, why)) if same => why.clone(),
        _ => {
            let lines = errors.iter().map(|(name, why)| format!("{name}: {why}"));
            lines.collect::<Vec<_>>().join("\n")
        }
    };
    (title, detail)
}

/// One message to one model of one project.
fn submission(project: &str, model: &Value, text: &str) -> String {
    let instance = model["instanceId"].as_str().unwrap_or_default();
    let slug = model["model"].as_str().unwrap_or_default();
    format!("{project}\n{instance}\n{slug}\n{text}")
}

/// Every thread gets a worktree, whatever the branch bar says for a single one.
fn own_worktree(chosen: Workspace, project: &Row, branch: Option<String>) -> Option<Workspace> {
    match chosen {
        Workspace::Worktree { .. } => Some(chosen),
        Workspace::Chosen(strategy) if strategy["type"] == "worktree" => {
            Some(Workspace::Chosen(strategy))
        }
        Workspace::Local | Workspace::Chosen(_) => match branch {
            Some(branch) => Some(Workspace::Chosen(
                json!({ "type": "worktree", "baseRef": branch }),
            )),
            None => Some(Workspace::Worktree {
                cwd: project.str("workspaceRoot")?.to_owned(),
                from_origin: false,
                repositories: None,
            }),
        },
    }
}

impl Composer {
    pub(super) fn launch_many(
        &mut self,
        text: String,
        title_seed: String,
        context: Vec<Value>,
        models: Vec<Value>,
        outgoing: Outgoing,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.project.clone() else {
            return;
        };
        let runtime_mode = self.runtime_mode(cx);
        let profile = self.picks.profile.clone();
        let page = self.context();
        let branch = page.and_then(|page| page.read(cx).new_thread().branch.clone());
        let chosen = self.new_workspace(&project, cx);
        let workspace = own_worktree(chosen, &project, branch);
        let cwd = project.str("workspaceRoot").map(str::to_owned);
        let uncertain = self.uncertain.clone();
        self.ask(
            cx,
            |data| async move {
                let (Some(workspace), Some(cwd)) = (workspace, cwd) else {
                    return Err(SendError::Refused(copy::SEVERAL_NEED_GIT));
                };
                let refs = data
                    .call(None, "vcs.listRefs", json!({ "cwd": cwd }))
                    .await?;
                if refs.get("isRepo") == Some(&json!(false)) {
                    return Err(SendError::Refused(copy::SEVERAL_NEED_GIT));
                }
                // Settled once, so that a failure below is one of the launch itself.
                let workspace = match workspace {
                    Workspace::Worktree { .. } => {
                        Workspace::Chosen(strategy(&data, workspace).await?)
                    }
                    workspace => workspace,
                };
                let mut attachments = outgoing.attachments;
                if !attachments.is_empty() {
                    let commands = data.thread_commands()?;
                    let stored = upload_all(&commands, attachments.clone()).await?;
                    for (held, stored) in attachments.iter_mut().zip(stored) {
                        held.stored = Some(stored);
                    }
                }
                let mut outcome = Outcome::default();
                for model in models {
                    let key = submission(project.id(), &model, &text);
                    if uncertain.contains(&key) {
                        outcome.fail(model, SendError::Refused(MAY_HAVE_STARTED));
                        continue;
                    }
                    let message = Launch {
                        thread_id: uuid_v4()?,
                        project_id: project.id().to_owned(),
                        text: text.clone(),
                        attachments: attachments.clone(),
                        title_seed: title_seed.clone(),
                        model_selection: model.clone(),
                        runtime_mode: runtime_mode.clone(),
                        context: context.clone(),
                        workspace: workspace.clone(),
                        profile: profile.clone(),
                    };
                    match launch(data.clone(), message).await {
                        Ok(()) => outcome.started += 1,
                        Err(error) => {
                            // The request left, and a lost answer looks like a refusal.
                            if matches!(error, SendError::Data(DataError::Rpc { .. })) {
                                outcome.uncertain.push(key);
                            }
                            outcome.fail(model, error);
                        }
                    }
                }
                Ok(outcome)
            },
            |this, result, window, cx| {
                let outcome = match result {
                    Ok(outcome) => outcome,
                    Err(error) => return this.sent(Err(error), window, cx),
                };
                let started = match outcome.started {
                    0 => None,
                    1 => Some("Started 1 thread in background".to_owned()),
                    count => Some(format!("Started {count} threads in background")),
                };
                this.uncertain.extend(outcome.uncertain);
                match outcome.first {
                    Some(error) => {
                        this.picks.fanout = Some(outcome.failed);
                        this.sent(Err(error), window, cx);
                        let (title, why) = failures(&outcome.errors);
                        this.report(Notice::error(title).detail(why), window, cx);
                    }
                    None => {
                        this.sent(Ok(()), window, cx);
                        if let Some(started) = started {
                            this.report(Notice::info(started), window, cx);
                        }
                    }
                }
            },
        );
    }
}
