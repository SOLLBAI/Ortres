//! Side chats (`useSideChat.ts`): a fork of the thread's latest stable point, shown in a tab
//! of its right panel.

use gpui_kit::*;
use ortres_client::thread_commands::uuid_v4;
use serde_json::{Value, json};

use super::draft::Notice;
use super::send::{DISPATCH, Message, SendError, deliver};
use super::state::Composer;
use super::strings as copy;
use crate::live::Live;
use crate::screens::thread::page::{PanelTab, ThreadEvent};

/// Whether a thread can start side chats.
pub struct Gate {
    /// The panel lists "Side chat" at all.
    pub offered: bool,
    /// Why one cannot start now.
    pub reason: Option<&'static str>,
}

pub fn gate(thread_id: Option<&str>, can_operate: bool, cx: &App) -> Gate {
    let shell = Live::get(cx).and_then(Live::shell);
    let row = shell.as_ref().zip(thread_id).and_then(|(shell, id)| {
        let snapshot = shell.snapshot.as_ref()?;
        snapshot.threads.iter().find(|row| row.id() == id)
    });
    let lineage = row.map(|row| &row.value()["lineage"]);
    let is_side = lineage.is_some_and(|lineage| lineage["sideChat"] == true);
    let is_subagent = lineage.is_some_and(|lineage| lineage["relationshipToParent"] == "subagent");
    let config = Live::get(cx).and_then(Live::server_config);
    let capable = config
        .as_ref()
        .is_some_and(|config| config["environment"]["capabilities"]["sideChats"] == true);
    let reason = if is_side {
        Some(copy::SIDE_FROM_SIDE)
    } else if is_subagent {
        Some(copy::SIDE_FROM_SUBAGENT)
    } else if config.is_none() {
        Some(copy::SIDE_NOT_READY)
    } else if !capable {
        Some(copy::SIDE_UNSUPPORTED)
    } else if thread_id.is_none() {
        Some(copy::SIDE_BEFORE_FIRST)
    } else {
        None
    };
    Gate {
        offered: can_operate && !is_side && !is_subagent && capable,
        reason,
    }
}

async fn dispatch(data: &crate::data::Data, command: Value) -> Result<(), SendError> {
    data.call(None, DISPATCH, command).await?;
    Ok(())
}

impl Composer {
    /// Forks the thread into a side chat, sends `message` there if there is one, and shows its
    /// tab. A side chat whose start fails is thrown away.
    pub(super) fn start_side_chat(&mut self, message: Option<Message>, cx: &mut Context<Self>) {
        let Some(source) = self.thread_id().map(str::to_owned) else {
            return;
        };
        if self.starting_side_chat {
            return;
        }
        self.starting_side_chat = true;
        let runtime_mode = self.runtime_mode(cx);
        // The fork starts with the thread's saved mode.
        let changes_mode = self.info.runtime_mode.as_ref() != Some(&runtime_mode);
        let had_message = message.is_some();
        self.ask(
            cx,
            move |data| async move {
                let target = uuid_v4()?;
                let fork = json!({
                    "type": "thread.fork",
                    "commandId": uuid_v4()?,
                    "createdBy": "user",
                    "creationSource": "web",
                    "sourceThreadId": source,
                    "targetThreadId": target,
                    "sourcePoint": { "type": "latest_stable" },
                    "sideChat": true,
                    // Stored on the server as the thread title, shared by every viewer.
                    "title": "Side chat",
                });
                dispatch(&data, fork).await?;
                let started = async {
                    if changes_mode {
                        let mode = json!({
                            "type": "thread.runtime-mode.set",
                            "commandId": uuid_v4()?,
                            "threadId": target,
                            "runtimeMode": runtime_mode,
                        });
                        dispatch(&data, mode).await?;
                    }
                    // Sent before the tab shows: closing a side chat without a run deletes it.
                    if let Some(mut message) = message {
                        message.thread_id = target.clone();
                        deliver(data.clone(), message).await?;
                    }
                    Ok::<(), SendError>(())
                };
                if let Err(error) = started.await {
                    if let Ok(command_id) = uuid_v4() {
                        let delete = json!({
                            "type": "thread.delete",
                            "commandId": command_id,
                            "threadId": target,
                            "onlyIfUnused": true,
                        });
                        let _ = dispatch(&data, delete).await;
                    }
                    return Err(error);
                }
                Ok(target)
            },
            move |this, result: Result<String, SendError>, window, cx| {
                this.starting_side_chat = false;
                match result {
                    Ok(thread) => {
                        if had_message {
                            this.sent(Ok(()), window, cx);
                        }
                        let tab = PanelTab::SideChat { thread };
                        if let Some(context) = this.context() {
                            context.update(cx, |_, cx| cx.emit(ThreadEvent::OpenPanel(tab)));
                        }
                    }
                    // A message goes back into the box, which says why.
                    Err(error) if had_message => this.sent(Err(error), window, cx),
                    Err(error) => {
                        let notice =
                            Notice::error(copy::SIDE_CHAT_NOT_STARTED).detail(error.to_string());
                        this.report(notice, window, cx);
                    }
                }
            },
        );
    }

    /// The panel's "Side chat": one without a message yet.
    pub(super) fn open_side_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gate = gate(self.thread_id(), self.can_operate(cx), cx);
        if let Some(reason) = gate.reason {
            let notice = Notice::error(copy::SIDE_CHAT_NOT_STARTED).detail(reason);
            self.report(notice, window, cx);
            return;
        }
        self.start_side_chat(None, cx);
    }
}
