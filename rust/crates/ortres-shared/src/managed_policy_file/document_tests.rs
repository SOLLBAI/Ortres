#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
use pretty_assertions::assert_eq;
use serde_json::Value;

use super::decode_managed_policy_document;

/// What `ManagedPolicyDocument` answers in TypeScript for each input, decoded as
/// `managedPolicyFile.ts` does.
const RECORDED: &str = r##"[
{"input":"{ not json","error":"Expected a valid JSON string"},
{"input":"","error":"Expected a valid JSON string"},
{"input":"[]","error":"Expected object"},
{"input":"null","error":"Expected object"},
{"input":"1","error":"Expected object"},
{"input":"\"x\"","error":"Expected object"},
{"input":null,"error":"Expected object"},
{"input":[],"error":"Expected object"},
{"input":1,"error":"Expected object"},
{"input":{},"error":"Missing key at [\"schemaVersion\"]"},
{"input":{"schemaVersion":1},"error":"Missing key at [\"organization\"]"},
{"input":{"organization":"x"},"error":"Missing key at [\"schemaVersion\"]"},
{"input":{"schemaVersion":2,"organization":"x"},"error":"Expected 1 at [\"schemaVersion\"]"},
{"input":{"schemaVersion":"1","organization":"x"},"error":"Expected 1 at [\"schemaVersion\"]"},
{"input":{"schemaVersion":1,"organization":" "},"error":"Expected a non-blank string at [\"organization\"]"},
{"input":{"schemaVersion":1,"organization":7},"error":"Expected string at [\"organization\"]"},
{"input":{"schemaVersion":1,"organization":null},"error":"Expected string at [\"organization\"]"},
{"input":{"schemaVersion":1,"organization":"  Example Corp "},"ok":{"schemaVersion":1,"organization":"Example Corp"}},
{"input":{"schemaVersion":1,"organization":"Example Corp","supportUrl":""},"error":"Expected a non-blank string at [\"supportUrl\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","supportUrl":" u "},"ok":{"schemaVersion":1,"organization":"Example Corp","supportUrl":"u"}},
{"input":{"schemaVersion":1,"organization":"Example Corp","supportUrl":null},"error":"Expected string at [\"supportUrl\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","extra":1},"error":"Expected no excess property at [\"extra\"]"},
{"input":{"extra":1},"error":"Expected no excess property at [\"extra\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","a-b":1,"z":2},"error":"Expected no excess property at [\"a-b\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","settings":[]},"error":"Expected object at [\"settings\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","settings":null},"error":"Expected object at [\"settings\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","settings":{"x":{"value":1}}},"error":"Missing key at [\"settings\"][\"x\"][\"locked\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","settings":{"x":{"locked":true}}},"error":"Missing key at [\"settings\"][\"x\"][\"value\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","settings":{"x":{"value":1,"locked":"yes"}}},"error":"Expected boolean at [\"settings\"][\"x\"][\"locked\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","settings":{"x":{"value":1,"locked":true,"more":1}}},"error":"Expected no excess property at [\"settings\"][\"x\"][\"more\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","settings":{"x":5}},"error":"Expected object at [\"settings\"][\"x\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","settings":{"a.b":{"value":null,"locked":false}}},"ok":{"schemaVersion":1,"organization":"Example Corp","settings":{"a.b":{"value":null,"locked":false}}}},
{"input":{"schemaVersion":1,"organization":"Example Corp","settings":{}},"ok":{"schemaVersion":1,"organization":"Example Corp","settings":{}}},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":[]},"error":"Expected object at [\"limits\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{}},"ok":{"schemaVersion":1,"organization":"Example Corp","limits":{}}},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"maxRuntimeMod":"auto"}},"error":"Expected no excess property at [\"limits\"][\"maxRuntimeMod\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"maxRuntimeMode":"yolo"}},"error":"Expected \"approval-required\" | \"auto-accept-edits\" | \"auto\" | \"full-access\" at [\"limits\"][\"maxRuntimeMode\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"maxRuntimeMode":"auto"}},"ok":{"schemaVersion":1,"organization":"Example Corp","limits":{"maxRuntimeMode":"auto"}}},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"clients":[]}},"error":"Missing key at [\"limits\"][\"clients\"][0]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"clients":"desktop"}},"error":"Expected array at [\"limits\"][\"clients\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"clients":["desktop","x"]}},"error":"Expected \"desktop\" | \"local-browser\" | \"remote\" at [\"limits\"][\"clients\"][1]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"clients":["x","y"]}},"error":"Expected \"desktop\" | \"local-browser\" | \"remote\" at [\"limits\"][\"clients\"][0]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"clients":["desktop","remote"]}},"ok":{"schemaVersion":1,"organization":"Example Corp","limits":{"clients":["desktop","remote"]}}},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"clients":{}}},"error":"Expected array at [\"limits\"][\"clients\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"connect":"no"}},"error":"Expected boolean at [\"limits\"][\"connect\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"webhookTasks":0}},"error":"Expected boolean at [\"limits\"][\"webhookTasks\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"connect":false,"futureLimit":true}},"error":"Expected no excess property at [\"limits\"][\"futureLimit\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"connect":"no","futureLimit":true}},"error":"Expected no excess property at [\"limits\"][\"futureLimit\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{}}},"ok":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{}}}},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":null}},"error":"Expected object at [\"limits\"][\"providers\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"other":1}}},"error":"Expected no excess property at [\"limits\"][\"providers\"][\"other\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"allowedDrivers":[]}}},"error":"Missing key at [\"limits\"][\"providers\"][\"allowedDrivers\"][0]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"allowedDrivers":["1bad"]}}},"error":"Expected a string matching the RegExp ^[a-zA-Z][a-zA-Z0-9_-]*$ at [\"limits\"][\"providers\"][\"allowedDrivers\"][0]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"allowedDrivers":[" codex "]}}},"ok":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"allowedDrivers":["codex"]}}}},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"allowedDrivers":[""]}}},"error":"Expected a non-blank string at [\"limits\"][\"providers\"][\"allowedDrivers\"][0]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"allowedDrivers":["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]}}},"error":"Expected a value with a length of at most 64 at [\"limits\"][\"providers\"][\"allowedDrivers\"][0]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"allowedDrivers":[5]}}},"error":"Expected string at [\"limits\"][\"providers\"][\"allowedDrivers\"][0]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"allowedDrivers":["codex","1bad"]}}},"error":"Expected a string matching the RegExp ^[a-zA-Z][a-zA-Z0-9_-]*$ at [\"limits\"][\"providers\"][\"allowedDrivers\"][1]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"allowedDrivers":["99999999999999999999999999999999999999999999999999999999999999999"]}}},"error":"Expected a value with a length of at most 64 at [\"limits\"][\"providers\"][\"allowedDrivers\"][0]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{}}}},"ok":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{}}}}},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":[]}}},"error":"Expected object at [\"limits\"][\"providers\"][\"instances\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{"codex":{}}}}},"error":"Missing key at [\"limits\"][\"providers\"][\"instances\"][\"codex\"][\"locked\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{"codex":1}}}},"error":"Expected object at [\"limits\"][\"providers\"][\"instances\"][\"codex\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{"codex":{"locked":true,"homePath":"/x"}}}}},"error":"Expected no excess property at [\"limits\"][\"providers\"][\"instances\"][\"codex\"][\"homePath\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{"1bad":{"locked":true}}}}},"error":"Expected a string matching the RegExp ^[a-zA-Z][a-zA-Z0-9_-]*$ at [\"limits\"][\"providers\"][\"instances\"][\"1bad\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{" codex ":{"locked":true}}}}},"ok":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{"codex":{"locked":true}}}}}},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{"":{"locked":true}}}}},"error":"Expected a non-blank string at [\"limits\"][\"providers\"][\"instances\"][\"\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{"codex":{"locked":true,"binaryPath":" "}}}}},"error":"Expected a non-blank string at [\"limits\"][\"providers\"][\"instances\"][\"codex\"][\"binaryPath\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{"codex":{"locked":true,"binaryPath":" /x ","launchArgs":" -a "}}}}},"ok":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{"codex":{"locked":true,"binaryPath":"/x","launchArgs":"-a"}}}}}},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{"codex":{"locked":1}}}}},"error":"Expected boolean at [\"limits\"][\"providers\"][\"instances\"][\"codex\"][\"locked\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{"codex":{"locked":true,"environment":[{"name":"1BAD","value":""}]}}}}},"error":"Expected a string matching the RegExp ^[a-zA-Z_][a-zA-Z0-9_]*$ at [\"limits\"][\"providers\"][\"instances\"][\"codex\"][\"environment\"][0][\"name\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{"codex":{"locked":true,"environment":[{"name":"OK"}]}}}}},"error":"Missing key at [\"limits\"][\"providers\"][\"instances\"][\"codex\"][\"environment\"][0][\"value\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{"codex":{"locked":true,"environment":[{"name":"OK","value":1}]}}}}},"error":"Expected string at [\"limits\"][\"providers\"][\"instances\"][\"codex\"][\"environment\"][0][\"value\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{"codex":{"locked":true,"environment":[{"name":"OK","value":"","x":1}]}}}}},"error":"Expected no excess property at [\"limits\"][\"providers\"][\"instances\"][\"codex\"][\"environment\"][0][\"x\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{"codex":{"locked":true,"environment":[{"name":" OK ","value":" v "}]}}}}},"ok":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{"codex":{"locked":true,"environment":[{"name":"OK","value":" v "}]}}}}}},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{"codex":{"locked":true,"environment":{}}}}}},"error":"Expected array at [\"limits\"][\"providers\"][\"instances\"][\"codex\"][\"environment\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{"codex":{"locked":true,"environment":[]}}}}},"ok":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{"codex":{"locked":true,"environment":[]}}}}}},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{"codex":{"locked":true,"environment":[{"name":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","value":""}]}}}}},"error":"Expected a value with a length of at most 128 at [\"limits\"][\"providers\"][\"instances\"][\"codex\"][\"environment\"][0][\"name\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"providers":{"instances":{"codex":{"locked":true,"environment":[3]}}}}},"error":"Expected object at [\"limits\"][\"providers\"][\"instances\"][\"codex\"][\"environment\"][0]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"updates":{}}},"error":"Missing key at [\"limits\"][\"updates\"][\"mode\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"updates":{"mode":"sometimes"}}},"error":"Expected \"auto\" | \"off\" at [\"limits\"][\"updates\"][\"mode\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"updates":{"mode":"auto","feedUrl":"http://u.example/t3"}}},"error":"Expected an https URL at [\"limits\"][\"updates\"][\"feedUrl\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"updates":{"mode":"auto","feedUrl":" https://u.example/t3 "}}},"ok":{"schemaVersion":1,"organization":"Example Corp","limits":{"updates":{"mode":"auto","feedUrl":"https://u.example/t3"}}}},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"updates":{"mode":"auto","feedUrl":"HTTPS://u"}}},"ok":{"schemaVersion":1,"organization":"Example Corp","limits":{"updates":{"mode":"auto","feedUrl":"HTTPS://u"}}}},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"updates":{"mode":"auto","feedUrl":""}}},"error":"Expected a non-blank string at [\"limits\"][\"updates\"][\"feedUrl\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"updates":{"mode":"auto","feedUrl":"https:// x"}}},"error":"Expected an https URL at [\"limits\"][\"updates\"][\"feedUrl\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"updates":{"mode":"auto","feedUrl":3}}},"error":"Expected string at [\"limits\"][\"updates\"][\"feedUrl\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"updates":{"mode":"off","allowNightly":null}}},"error":"Expected boolean at [\"limits\"][\"updates\"][\"allowNightly\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"updates":{"mode":"auto","pinVersion":"1.2.3"}}},"error":"Expected no excess property at [\"limits\"][\"updates\"][\"pinVersion\"]"},
{"input":{"schemaVersion":1,"organization":"Example Corp","limits":{"updates":{"mode":"manual"}}},"error":"Expected \"auto\" | \"off\" at [\"limits\"][\"updates\"][\"mode\"]"}
]"##;

#[test]
fn answers_what_the_typescript_schema_answers() {
    let cases: Vec<Value> = serde_json::from_str(RECORDED).unwrap();
    assert_eq!(cases.len(), 90);
    for case in cases {
        let expected = match case.get("ok") {
            Some(document) => Ok(document.to_string()),
            None => Err(case["error"].as_str().unwrap().to_string()),
        };
        let answer = decode_managed_policy_document(&case["input"]);
        assert_eq!(
            answer.map(|document| document.to_string()),
            expected,
            "{case}"
        );
    }
}

#[test]
fn writes_keys_in_schema_order() {
    let input = r##"{"limits":{"updates":{"allowNightly":false,"feedUrl":" https://u/x","mode":"auto"},"providers":{"instances":{" codex ":{"launchArgs":"-a","environment":[{"value":"é","name":"B"}],"locked":true},"claudeAgent":{"locked":false}},"allowedDrivers":["codex"]},"connect":false,"clients":["desktop"]},"settings":{"b":{"locked":true,"value":{"z":1,"a":1}},"a":{"value":1e+21,"locked":false}},"supportUrl":"u","organization":" Example Corp ","schemaVersion":1}"##;
    let document = decode_managed_policy_document(&input.into()).unwrap();
    let expected = r##"{"schemaVersion":1,"organization":"Example Corp","supportUrl":"u","settings":{"b":{"value":{"z":1,"a":1},"locked":true},"a":{"value":1e+21,"locked":false}},"limits":{"clients":["desktop"],"connect":false,"providers":{"allowedDrivers":["codex"],"instances":{"codex":{"locked":true,"environment":[{"name":"B","value":"é"}],"launchArgs":"-a"},"claudeAgent":{"locked":false}}},"updates":{"mode":"auto","feedUrl":"https://u/x","allowNightly":false}}}"##;
    let expected: Value = serde_json::from_str(expected).unwrap();
    assert_eq!(document.to_string(), expected.to_string());
}
