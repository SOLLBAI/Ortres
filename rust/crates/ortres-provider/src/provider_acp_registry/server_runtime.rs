use tokio::process::Command;
use tokio::sync::mpsc;

use crate::acp_connection::{AcpConnectionError, AcpIncoming, AcpRpcId};
use crate::acp_session_update::ParsedSessionUpdate;
use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::ResolvedAcpRegistryAgent;
use crate::server_acp_session_runtime::{
    AcpSession, AcpSessionOptions, AcpSessionRuntime, AcpStartupError, AcpStartupOptions,
};
use serde_json::{Value, json};

pub struct RunningRegistrySession {
    pub runtime: AcpSessionRuntime,
    pub session: AcpSession,
    pub incoming: mpsc::Receiver<AcpIncoming>,
}

impl ResolvedAcpRegistryAgent {
    pub async fn start_session(
        &self,
        startup: AcpStartupOptions,
        session: &AcpSessionOptions,
    ) -> Result<RunningRegistrySession, AcpStartupError> {
        let mut command = Command::new(&self.spawn.command);
        command
            .args(&self.spawn.args)
            .current_dir(&self.spawn.cwd)
            .env_clear()
            .envs(&self.spawn.env);
        let (runtime, incoming) = AcpSessionRuntime::start(&mut command, startup).await?;
        match runtime.open_session(session).await {
            Ok(session) => Ok(RunningRegistrySession {
                runtime,
                session,
                incoming,
            }),
            Err(error) => {
                let _ = runtime.stop().await;
                Err(error)
            }
        }
    }
}

pub enum RegistrySessionEvent {
    Update(ParsedSessionUpdate),
    Permission { id: AcpRpcId, request: Value },
    Other(AcpIncoming),
}

impl RunningRegistrySession {
    pub async fn next_event(&mut self) -> Result<Option<RegistrySessionEvent>, AcpConnectionError> {
        let Some(event) = self.incoming.recv().await else {
            return Ok(None);
        };
        if let Some(update) = self.session.parse_update(&event) {
            self.session.apply_config_update(&update);
            return Ok(Some(RegistrySessionEvent::Update(update)));
        }
        if let AcpIncoming::Request { ref id, .. } = event
            && let Some(request) = self.session.permission_request(&event)?
        {
            return Ok(Some(RegistrySessionEvent::Permission {
                id: id.clone(),
                request,
            }));
        }
        Ok(Some(RegistrySessionEvent::Other(event)))
    }

    pub async fn answer_permission(
        &self,
        id: AcpRpcId,
        selected_option_id: Option<&str>,
    ) -> Result<(), AcpConnectionError> {
        let outcome = match selected_option_id {
            Some(option_id) => json!({"outcome":"selected","optionId":option_id}),
            None => json!({"outcome":"cancelled"}),
        };
        self.runtime
            .connection
            .respond(id, Ok(json!({"outcome":outcome})))
            .await
    }
}

#[cfg(test)]
mod tests {
    use std::{error::Error, time::Duration};

    use serde_json::{Value, json};

    use super::*;
    use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::AcpSpawnInput;

    const AGENT: &str = r#"
const readline = require('node:readline');
const write = (frame) => console.log(JSON.stringify({jsonrpc:'2.0', ...frame}));
let prompt;
readline.createInterface({input:process.stdin}).on('line', line => {
  const request = JSON.parse(line);
  const {id, method, params} = request;
  if (method === 'initialize') write({id, result:{protocolVersion:1}});
  if (method === 'session/new') write({id, result:{sessionId:'url'}});
  if (method === 'session/prompt') {
    prompt = request;
    write({id:'approval',method:'session/request_permission',params:{sessionId:params.sessionId,
      title:'Continue?',options:[{optionId:'allow',name:'Allow',kind:'allow_once'}]}});
  }
  if (id === 'approval' && request.result?.outcome?.optionId === 'allow') {
    const {id, params} = prompt;
    write({method:'session/update',params:{sessionId:params.sessionId,
      update:{sessionUpdate:'state_update',state:'idle',stopReason:'refusal'},_meta:null}});
    write({id,result:{stopReason:'refusal'}});
  }
});
"#;

    #[tokio::test]
    async fn registry_session_delivers_the_node_fixture_update() -> Result<(), Box<dyn Error>> {
        let cases: Vec<Value> =
            serde_json::from_str(include_str!("../../../../fixtures/acp_decode/cases.json"))?;
        let expected = json!({
            "sessionId":"url","update":{"sessionUpdate":"state_update","state":"idle","stopReason":"refusal"},"_meta":null
        });
        assert!(cases.iter().any(|case| case["root"] == "session_update"
            && case["ok"] == true
            && case["output"] == expected));

        let cwd = std::env::current_dir()?.to_string_lossy().into_owned();
        let resolved = ResolvedAcpRegistryAgent {
            agent: None,
            distribution: "local".to_owned(),
            spawn: AcpSpawnInput {
                command: "node".to_owned(),
                args: vec!["-e".to_owned(), AGENT.to_owned()],
                cwd: cwd.clone(),
                env: std::env::vars().collect(),
                shell: Some(false),
            },
        };
        let options = AcpSessionOptions {
            cwd,
            resume_id: None,
            prefer_resume: false,
            mcp_servers: vec![],
            additional_directories: vec![],
            meta: None,
            auth_method_id: None,
            authenticate_on_required: true,
        };
        let mut running = resolved
            .start_session(
                AcpStartupOptions {
                    client_info: json!({"name":"Ortres","version":"1"}),
                    client_capabilities: json!({}),
                    initialize_meta: None,
                    startup_timeout: Some(Duration::from_secs(5)),
                    eager_auth_method: None,
                },
                &options,
            )
            .await?;
        let connection = running.runtime.connection.clone();
        let session_id = running.session.id.clone();
        let prompt = connection.request(
            "session/prompt",
            json!({"sessionId":session_id,"prompt":[]}),
        );
        let events = async {
            let Some(RegistrySessionEvent::Permission { id, request }) =
                running.next_event().await?
            else {
                return Err("missing permission request".into());
            };
            assert_eq!(request["options"][0]["optionId"], "allow");
            running.answer_permission(id, Some("allow")).await?;
            Ok::<_, Box<dyn Error>>(running.incoming.recv().await)
        };
        let (result, event) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(prompt, events)
        })
        .await?;
        let event = event?;
        running.runtime.stop().await?;
        assert_eq!(result?["stopReason"], "refusal");
        assert_eq!(
            event,
            Some(AcpIncoming::Notification {
                method: "session/update".to_owned(),
                params: expected
            })
        );
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires installed Kilo and Cline ACP Registry CLI entry points"]
    async fn real_registry_agents_match_clean_profile_startup() -> Result<(), Box<dyn Error>> {
        let mut failures = Vec::new();
        for (name, variable, arg) in [
            ("Kilo", "ORTRES_TEST_KILO_ENTRY", "acp"),
            ("Cline", "ORTRES_TEST_CLINE_ENTRY", "--acp"),
        ] {
            let directory = tempfile::tempdir()?;
            let cwd = directory.path().to_string_lossy().into_owned();
            let profile = directory.path().join("profile");
            std::fs::create_dir(&profile)?;
            let profile = profile.to_string_lossy().into_owned();
            let mut env: std::collections::HashMap<_, _> = std::env::vars().collect();
            for variable in [
                "HOME",
                "USERPROFILE",
                "APPDATA",
                "LOCALAPPDATA",
                "XDG_CONFIG_HOME",
                "XDG_DATA_HOME",
                "XDG_CACHE_HOME",
            ] {
                env.insert(variable.to_owned(), profile.clone());
            }
            let resolved = ResolvedAcpRegistryAgent {
                agent: None,
                distribution: "npx".to_owned(),
                spawn: AcpSpawnInput {
                    command: "node".to_owned(),
                    args: vec![std::env::var(variable)?, arg.to_owned()],
                    cwd: cwd.clone(),
                    env,
                    shell: Some(false),
                },
            };
            let session = resolved
                .start_session(
                    AcpStartupOptions {
                        client_info: json!({"name":"Ortres","version":"1"}),
                        client_capabilities: json!({}),
                        initialize_meta: None,
                        startup_timeout: Some(Duration::from_secs(20)),
                        eager_auth_method: None,
                    },
                    &AcpSessionOptions {
                        cwd,
                        resume_id: None,
                        prefer_resume: false,
                        mcp_servers: vec![],
                        additional_directories: vec![],
                        meta: None,
                        auth_method_id: None,
                        authenticate_on_required: false,
                    },
                )
                .await;
            match session {
                Ok(session) => {
                    if session.session.id.is_empty() {
                        failures.push(format!("{name} returned an empty session ID"));
                    }
                    session.runtime.stop().await?;
                }
                Err(AcpStartupError::Connection(AcpConnectionError::Agent(error)))
                    if name == "Cline" && error.code == -32000 => {}
                Err(error) => failures.push(format!("{name}: {error}")),
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join("\n").into())
        }
    }
}
