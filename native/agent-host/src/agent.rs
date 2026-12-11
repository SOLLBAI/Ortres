//! ACP wiring: the agent side of the protocol over one stdio connection,
//! serving any number of sessions. Handlers only enqueue work and return, so
//! the dispatch loop never waits on an LLM or a tool.

use std::path::PathBuf;
use std::sync::Arc;

use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema::{
    AgentCapabilities, CancelNotification, CloseSessionRequest, CloseSessionResponse,
    Implementation, InitializeRequest, InitializeResponse, LoadSessionRequest, LoadSessionResponse,
    McpCapabilities, Meta, NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse,
    SessionCapabilities, SessionCloseCapabilities,
};
use agent_client_protocol::{Agent, Client, ConnectTo, Error};
use serde_json::json;

use crate::config::LlmOverrides;
use crate::session::{Notify, SessionInit, Shared, replay};

fn overrides(meta: &Option<Meta>) -> LlmOverrides {
    meta.as_ref()
        .and_then(|m| m.get("m3"))
        .and_then(|m| m.get("llm"))
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}

fn notifier(cx: &ConnectionTo<Client>) -> Notify {
    let cx = cx.clone();
    Arc::new(move |n| {
        let _ = cx.send_notification(n);
    })
}

fn err(msg: impl Into<String>) -> Error {
    let msg = msg.into();
    Error::internal_error().data(json!({ "message": msg }))
}

/// Serve ACP on `transport` until the client disconnects.
pub async fn serve(
    shared: Arc<Shared>,
    transport: impl ConnectTo<Agent> + 'static,
) -> agent_client_protocol::Result<()> {
    let s_new = shared.clone();
    let s_load = shared.clone();
    let s_prompt = shared.clone();
    let s_cancel = shared.clone();
    let s_close = shared.clone();
    Agent
        .v1()
        .name("m3-agent-host")
        .on_receive_request(
            async move |req: InitializeRequest, responder, _cx| {
                let mut meta = Meta::new();
                meta.insert(
                    "m3".into(),
                    json!({ "multiSession": true, "flavor": "m3-native" }),
                );
                responder.respond(
                    InitializeResponse::new(req.protocol_version)
                        .agent_capabilities(
                            AgentCapabilities::new()
                                .load_session(true)
                                .session_capabilities(
                                    SessionCapabilities::new()
                                        .close(SessionCloseCapabilities::new()),
                                )
                                .mcp_capabilities(McpCapabilities::new().http(true)),
                        )
                        .agent_info(Implementation::new(
                            "m3-agent-host",
                            env!("CARGO_PKG_VERSION"),
                        ))
                        .meta(meta),
                )
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: NewSessionRequest, responder, cx| {
                let shared = s_new.clone();
                let id = uuid::Uuid::new_v4().to_string();
                let llm = shared.cfg.llm.with_overrides(&overrides(&req.meta));
                let notify = notifier(&cx);
                tokio::spawn(async move {
                    if let Err(e) = shared
                        .store
                        .create_session(id.clone(), req.cwd.to_string_lossy().into_owned())
                        .await
                    {
                        let _ = responder
                            .respond_with_error(err(format!("could not create session: {e:#}")));
                        return;
                    }
                    shared.spawn_session(
                        SessionInit {
                            id: id.clone(),
                            cwd: req.cwd,
                            llm,
                            mcp_servers: req.mcp_servers,
                            history: vec![],
                        },
                        notify,
                    );
                    let _ = responder.respond(NewSessionResponse::new(id));
                });
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: LoadSessionRequest, responder, cx| {
                let shared = s_load.clone();
                let llm = shared.cfg.llm.with_overrides(&overrides(&req.meta));
                let notify = notifier(&cx);
                tokio::spawn(async move {
                    let id = req.session_id.0.to_string();
                    let row = match shared.store.load(id.clone()).await {
                        Ok(Some(row)) => row,
                        Ok(None) => {
                            let _ = responder.respond_with_error(
                                Error::invalid_params()
                                    .data(json!({ "message": format!("unknown session {id}") })),
                            );
                            return;
                        }
                        Err(e) => {
                            let _ = responder
                                .respond_with_error(err(format!("could not load session: {e:#}")));
                            return;
                        }
                    };
                    let cwd = if req.cwd.as_os_str().is_empty() {
                        PathBuf::from(&row.cwd)
                    } else {
                        req.cwd.clone()
                    };
                    if cwd.to_string_lossy() != row.cwd {
                        let _ = shared
                            .store
                            .create_session(id.clone(), cwd.to_string_lossy().into_owned())
                            .await;
                    }
                    replay(&row.messages, &id, &notify);
                    shared.spawn_session(
                        SessionInit {
                            id,
                            cwd,
                            llm,
                            mcp_servers: req.mcp_servers,
                            history: row.messages,
                        },
                        notify,
                    );
                    let _ = responder.respond(LoadSessionResponse::new());
                });
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: PromptRequest, responder, _cx| {
                let id = req.session_id.0.to_string();
                s_prompt.prompt(
                    &id,
                    req.prompt,
                    Box::new(move |result| {
                        let _ = match result {
                            Ok(stop) => responder.respond(PromptResponse::new(stop)),
                            Err(e) => responder.respond_with_error(err(e)),
                        };
                    }),
                );
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |n: CancelNotification, _cx| {
                s_cancel.cancel(&n.session_id.0);
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |req: CloseSessionRequest, responder, _cx| {
                s_close.close(&req.session_id.0);
                let _ = responder.respond(CloseSessionResponse::new());
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_to(transport)
        .await
}
