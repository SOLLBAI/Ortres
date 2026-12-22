use std::{error::Error, time::Duration};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf};
use tokio::sync::mpsc;
use tokio::time::timeout;

use super::{AcpConnection, AcpConnectionError, AcpIncoming, AcpRpcError, AcpRpcId};

struct Agent {
    input: BufReader<ReadHalf<DuplexStream>>,
    output: WriteHalf<DuplexStream>,
}

impl Agent {
    async fn recv(&mut self) -> Result<Value, Box<dyn Error>> {
        let mut line = String::new();
        self.input.read_line(&mut line).await?;
        assert!(line.ends_with('\n'));
        Ok(serde_json::from_str(&line)?)
    }

    async fn send(&mut self, frame: Value) -> Result<(), Box<dyn Error>> {
        self.output.write_all(frame.to_string().as_bytes()).await?;
        self.output.write_all(b"\n").await?;
        Ok(())
    }
}

fn connect() -> (AcpConnection, mpsc::Receiver<AcpIncoming>, Agent) {
    let (client, agent) = tokio::io::duplex(4096);
    let (stdout, stdin) = tokio::io::split(client);
    let (connection, events) = AcpConnection::connect(stdout, stdin);
    let (input, output) = tokio::io::split(agent);
    (
        connection,
        events,
        Agent {
            input: BufReader::new(input),
            output,
        },
    )
}

#[tokio::test]
async fn requests_match_out_of_order_responses() -> Result<(), Box<dyn Error>> {
    timeout(Duration::from_secs(5), async {
        let (connection, _events, mut agent) = connect();
        let client = async {
            let (first, second) = tokio::join!(
                connection.request("_first", json!({"value": 1})),
                connection.request("_second", json!({"value": 2})),
            );
            assert_eq!(first?, json!(1));
            assert_eq!(second?, json!(2));
            Ok::<_, Box<dyn Error>>(())
        };
        let peer = async {
            let first = agent.recv().await?;
            let second = agent.recv().await?;
            assert_ne!(first["id"], second["id"]);
            for request in [second, first] {
                assert_eq!(request["jsonrpc"], "2.0");
                let expected = if request["method"] == "_first" { 1 } else { 2 };
                assert_eq!(request["params"]["value"], expected);
                agent
                    .send(json!({"jsonrpc":"2.0","id":request["id"],"result":expected}))
                    .await?;
            }
            Ok::<_, Box<dyn Error>>(())
        };
        tokio::try_join!(client, peer)?;
        Ok::<_, Box<dyn Error>>(())
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn routes_notifications_and_responds_to_agent_requests() -> Result<(), Box<dyn Error>> {
    timeout(Duration::from_secs(5), async {
        let (connection, mut events, mut agent) = connect();
        agent.send(json!({"jsonrpc":"2.0","method":"session/update","params":{
            "sessionId":"s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hello"}}
        }})).await?;
        let Some(AcpIncoming::Notification { method, params }) = events.recv().await else {
            return Err("expected notification".into());
        };
        assert_eq!(method, "session/update");
        assert_eq!(params["update"]["content"]["text"], "hello");

        for (id, result) in [
            (json!("7"), Ok(json!({"accepted":true}))),
            (json!(7), Err(AcpRpcError { code: -32601, message: "Method not found".to_owned(), data: None })),
        ] {
            agent.send(json!({"jsonrpc":"2.0","id":id,"method":"_request","params":{"test":true}})).await?;
            let Some(AcpIncoming::Request { id: request_id, method, params }) = events.recv().await else {
                return Err("expected agent request".into());
            };
            assert_eq!(method, "_request");
            assert_eq!(params, json!({"test":true}));
            assert_eq!(request_id, serde_json::from_value::<AcpRpcId>(id.clone())?);
            connection.respond(request_id, result.clone()).await?;
            let response = agent.recv().await?;
            assert_eq!(response["id"], id);
            match result {
                Ok(result) => assert_eq!(response["result"], result),
                Err(error) => assert_eq!(response["error"]["code"], error.code),
            }
        }
        connection.notify("session/cancel", json!({"sessionId":"s"})).await?;
        assert_eq!(agent.recv().await?, json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"s"}}));
        Ok::<_, Box<dyn Error>>(())
    }).await??;
    Ok(())
}

#[tokio::test]
async fn stdout_eof_fails_all_pending_and_future_requests() -> Result<(), Box<dyn Error>> {
    timeout(Duration::from_secs(5), async {
        let (connection, mut events, mut agent) = connect();
        let client = async {
            let (first, second) = tokio::join!(
                connection.request("_first", Value::Null),
                connection.request("_second", Value::Null),
            );
            assert_eq!(first, Err(AcpConnectionError::Closed));
            assert_eq!(second, Err(AcpConnectionError::Closed));
            assert_eq!(
                connection.request("_later", Value::Null).await,
                Err(AcpConnectionError::Closed)
            );
            assert_eq!(events.recv().await, None);
            Ok::<_, Box<dyn Error>>(())
        };
        let peer = async {
            agent.recv().await?;
            agent.recv().await?;
            agent.output.shutdown().await?;
            Ok::<_, Box<dyn Error>>(())
        };
        tokio::try_join!(client, peer)?;
        Ok::<_, Box<dyn Error>>(())
    })
    .await??;
    Ok(())
}
