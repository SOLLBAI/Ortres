use std::net::TcpListener;

use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;

const CASES: &str = include_str!("../../../../fixtures/golden/agent-device-launcher/cases.json");
const NODE: &str = include_str!("../../../../fixtures/golden/agent-device-launcher/node.json");
const BOUND: [&str; 8] = [
    "--platform",
    "ios",
    "--udid",
    "phone",
    "--config",
    "$config",
    "--session",
    "s",
];

fn strings(value: &Value) -> Vec<String> {
    let values = value.as_array().into_iter().flatten();
    values
        .map(|value| value.as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn starts_and_refuses_the_same_commands_as_the_launcher_of_node() {
    let directory = tempfile::tempdir().unwrap();
    let file = |name: &str| directory.path().join(name).to_string_lossy().into_owned();
    let config = file("config.json");
    std::fs::write(file("entry.mjs"), "").unwrap();
    let open = TcpListener::bind("127.0.0.1:0").unwrap();
    let gone = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = |listener: &TcpListener| listener.local_addr().unwrap().port().to_string();
    let (open_port, gone_port) = (port(&open), port(&gone));
    drop(gone);
    let fill = |text: &str| {
        text.replace("$open", &open_port)
            .replace("$closed", &gone_port)
            .replace("$config", &config)
    };
    let mask = |text: &str| {
        text.replace(&config, "$config")
            .replace(&format!(":{open_port}"), ":$open")
            .replace(&format!(":{gone_port}"), ":$closed")
    };

    let cases: Vec<Value> = serde_json::from_str(CASES).unwrap();
    let recorded: Vec<Value> = serde_json::from_str(NODE).unwrap();
    assert_eq!(cases.len(), recorded.len());
    for (case, node) in cases.iter().zip(&recorded) {
        let flags = match case.get("bound") {
            Some(flags) => strings(flags),
            None => BOUND.map(str::to_owned).to_vec(),
        };
        let is_missing = case["missing"] == true;
        let bound = Bound {
            node: "node".to_owned(),
            entry: file(if is_missing { "gone.mjs" } else { "entry.mjs" }),
            args: flags.iter().map(|flag| fill(flag)).collect(),
        };
        let url = fill(case["url"].as_str().unwrap_or_default());
        std::fs::write(&config, json!({ "daemonBaseUrl": url }).to_string()).unwrap();
        let args: Vec<String> = strings(&case["args"]).iter().map(|arg| fill(arg)).collect();
        let planned = plan(&bound, &args).and_then(|plan| {
            plan.daemon.as_ref().map_or(Ok(()), check_daemon)?;
            Ok(plan.args)
        });
        let mut answer = json!({ "name": case["name"] });
        match planned {
            Ok(args) => {
                let args: Vec<String> = args.iter().map(|arg| mask(arg)).collect();
                answer["code"] = json!(0);
                answer["started"] = json!(args);
                answer["refused"] = json!("");
            }
            Err(reason) => {
                answer["code"] = json!(1);
                answer["refused"] = json!(mask(&reason));
            }
        }
        assert_eq!(&answer, node);
    }
}

#[test]
fn a_launcher_whose_node_is_gone_is_out_of_date() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("agent-device-launcher.json");
    let argv = [file.to_string_lossy().into_owned(), "help".to_owned()];
    let refused = |argv: &[String]| start(argv).err();
    assert_eq!(refused(&[]).as_deref(), Some(STALE_RUNTIME));
    assert_eq!(refused(&argv).as_deref(), Some(STALE_RUNTIME));
    let node = directory.path().join("node").to_string_lossy().into_owned();
    let bound = Bound {
        node: node.clone(),
        entry: node.clone(),
        args: Vec::new(),
    };
    std::fs::write(&file, serde_json::to_vec(&bound).unwrap()).unwrap();
    assert_eq!(refused(&argv).as_deref(), Some(STALE_RUNTIME));
    std::fs::write(&node, "").unwrap();
    let command = start(&argv).unwrap();
    assert_eq!(command.get_program().to_string_lossy(), node);
    let args: Vec<_> = command.get_args().collect();
    assert_eq!(args, [node.as_str(), "help"]);
}
