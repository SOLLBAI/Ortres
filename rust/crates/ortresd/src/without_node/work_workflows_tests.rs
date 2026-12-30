use pretty_assertions::assert_eq;

use super::*;
use crate::without_node::js_helper::tests::{
    on_desktop_without_node, refusal, with_script, without_node,
};

/// Tells of itself and of what it was asked to load.
const SCRIPT: &str = r#"
import { createInterface } from "node:readline";
const loads = [];
const lines = createInterface({ input: process.stdin });
lines.on("line", (line) => {
  const { id, tag, payload } = JSON.parse(line);
  const answer = (value) => process.stdout.write(JSON.stringify({ answer: id, value }) + "\n");
  if (tag === "workflowLoad") {
    loads.push(payload);
    answer({ definitions: [] });
  }
  if (tag === "workflowEncode") answer({ value: { pid: process.pid, loads } });
  if (tag === "workflowHookKey") process.exit(1);
});
lines.on("close", () => process.exit(0));
"#;

fn code_over(helper: Arc<JsHelper>, idle: Duration) -> Arc<WorkflowCode> {
    let find: FindHelper = Arc::new(move || std::future::ready(Some(Arc::clone(&helper))).boxed());
    WorkflowCode::over(find, Arc::default(), idle)
}

async fn ask(code: &Arc<WorkflowCode>, tag: &str, payload: Value) -> Value {
    code.answer(tag, &payload).unwrap().await.unwrap()
}

#[tokio::test]
async fn the_desktop_runtime_runs_the_code_as_a_node() {
    let folder = tempfile::tempdir().unwrap();
    let script = folder.path().join("helper.mjs");
    let answers = r#"process.stdin.once("data", (line) => console.log(JSON.stringify(
        { answer: JSON.parse(line).id, value: process.env.ELECTRON_RUN_AS_NODE ?? null })));
        process.stdin.on("end", () => process.exit(0));"#;
    std::fs::write(&script, answers).unwrap();
    let code = code_over(on_desktop_without_node(script), IDLE);
    let encode = json!({ "definition": "definition-1-1", "input": null });
    assert_eq!(ask(&code, "workflowEncode", encode).await, "1");
    code.close().await;
}

#[tokio::test]
async fn a_computer_without_node_says_so_of_each_file() {
    let code = code_over(without_node(), IDLE);
    let refused = refusal(Sdk::Workflows);
    let load = json!({ "module": "/w/a.ts", "load": 1 });
    assert_eq!(
        ask(&code, "workflowLoad", load).await,
        json!({ "error": { "cause": refused, "stack": "" } })
    );
    let encode = json!({ "definition": "definition-1-1", "input": null });
    assert_eq!(
        ask(&code, "workflowEncode", encode).await,
        json!({ "error": refused })
    );
    assert!(code.answer("scheduledTaskReady", &Value::Null).is_none());
}

#[tokio::test]
async fn the_process_ends_when_idle_and_the_next_knows_the_files_again() {
    let folder = tempfile::tempdir().unwrap();
    let script = folder.path().join("helper.mjs");
    std::fs::write(&script, SCRIPT).unwrap();
    let code = code_over(with_script(script), Duration::from_millis(50));
    let (kept, changed) = (folder.path().join("a.ts"), folder.path().join("b.ts"));
    for (load, module) in [&kept, &changed].into_iter().enumerate() {
        std::fs::write(module, "one").unwrap();
        let load = json!({ "module": module, "load": load + 1 });
        let loaded = ask(&code, "workflowLoad", load).await;
        assert_eq!(loaded, json!({ "definitions": [] }));
    }
    let ended = async {
        while code.process.lock().await.is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let limit = Duration::from_secs(20);
    tokio::time::timeout(limit, ended).await.unwrap();

    std::fs::write(&changed, "two").unwrap();
    let draft = folder.path().join(".b.ts.kept-2.ts");
    let told = ask(&code, "workflowEncode", json!({})).await;
    assert_eq!(
        told["value"]["loads"],
        json!([{ "module": kept, "load": 1 }, { "module": draft, "load": 2 }])
    );
    assert!(!draft.exists());

    let stopped = ask(&code, "workflowHookKey", json!({})).await;
    assert_eq!(stopped, json!({ "error": STOPPED }));
    let next = ask(&code, "workflowEncode", json!({})).await;
    assert_ne!(next["value"]["pid"], told["value"]["pid"]);
    code.close().await;
}
