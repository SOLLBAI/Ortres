use tokio::process::Command;
use tokio::sync::mpsc;

use crate::acp_connection::AcpIncoming;
use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::ResolvedAcpRegistryAgent;
use crate::server_acp_session_runtime::{
    AcpSession, AcpSessionOptions, AcpSessionRuntime, AcpStartupError, AcpStartupOptions,
};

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

#[cfg(test)]
mod tests {
    use std::{error::Error, time::Duration};

    use serde_json::{Value, json};

    use super::*;
    use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::AcpSpawnInput;

    const AGENT: &str = r#"
const readline = require('node:readline');
const write = (frame) => console.log(JSON.stringify({jsonrpc:'2.0', ...frame}));
readline.createInterface({input:process.stdin}).on('line', line => {
  const request = JSON.parse(line);
  const {id, method, params} = request;
  if (method === 'initialize') write({id, result:{protocolVersion:1}});
  if (method === 'session/new') write({id, result:{sessionId:'url'}});
  if (method === 'session/prompt') {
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
        let (result, event) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(running.session.prompt(vec![]), running.incoming.recv())
        })
        .await?;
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
}
