//! One message to several models, from `useMultipleModelSend.ts`: a background thread for each,
//! in a worktree of its own. The models that fail stay chosen and the message comes back.

use gpui_kit::*;
use ortres_client::store::Row;
use ortres_client::thread_commands::uuid_v4;
use serde_json::{Value, json};

use super::draft::{Notice, Outgoing};
use super::send::{Launch, SendError, Workspace, launch, upload_all};
use super::state::Composer;
use super::strings as copy;

struct Outcome {
    started: usize,
    /// The models whose thread did not start.
    failed: Vec<Value>,
    /// The first of them, and why.
    error: Option<(String, SendError)>,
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
                let mut attachments = outgoing.attachments;
                if !attachments.is_empty() {
                    let commands = data.thread_commands()?;
                    let stored = upload_all(&commands, attachments.clone()).await?;
                    for (held, stored) in attachments.iter_mut().zip(stored) {
                        held.stored = Some(stored);
                    }
                }
                let mut outcome = Outcome {
                    started: 0,
                    failed: Vec::new(),
                    error: None,
                };
                for model in models {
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
                            if outcome.error.is_none() {
                                let name = model["model"].as_str().unwrap_or_default();
                                outcome.error = Some((name.to_owned(), error));
                            }
                            outcome.failed.push(model);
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
                match outcome.error {
                    Some((model, error)) => {
                        this.picks.fanout = Some(outcome.failed);
                        let why = error.to_string();
                        this.sent(Err(error), window, cx);
                        let title = format!("Could not start {model}");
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
