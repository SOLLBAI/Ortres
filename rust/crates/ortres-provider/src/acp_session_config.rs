use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpSessionMode {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpSessionModeState {
    pub current_mode_id: String,
    pub available_modes: Vec<AcpSessionMode>,
}

pub fn js_trim(value: &str) -> &str {
    value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

pub fn find_model_config_option(config_options: Option<&Value>) -> Option<&Value> {
    let arr = config_options?.as_array()?;
    for opt in arr {
        let obj = opt.as_object()?;
        let category = obj.get("category").and_then(|v| v.as_str());
        let typ = obj.get("type").and_then(|v| v.as_str());
        let id = obj.get("id").and_then(|v| v.as_str());
        if category == Some("model")
            && typ == Some("select")
            && let Some(id_str) = id
            && !js_trim(id_str).is_empty()
        {
            return Some(opt);
        }
    }
    None
}

pub fn extract_model_config_id(session_response: &Value) -> Option<String> {
    let config_options = session_response.get("configOptions");
    let opt = find_model_config_option(config_options)?;
    let id = opt.get("id").and_then(|v| v.as_str())?;
    Some(js_trim(id).to_owned())
}

pub fn find_session_config_option<'a>(
    config_options: Option<&'a Value>,
    config_id: &str,
) -> Option<&'a Value> {
    if js_trim(config_id).is_empty() {
        return None;
    }
    let arr = config_options?.as_array()?;
    let target = js_trim(config_id);
    for opt in arr {
        let obj = opt.as_object()?;
        if let Some(id) = obj.get("id").and_then(|v| v.as_str())
            && js_trim(id) == target
        {
            return Some(opt);
        }
    }
    None
}

pub fn collect_session_config_option_values(config_option: &Value) -> Vec<String> {
    let obj = match config_option.as_object() {
        Some(o) => o,
        None => return vec![],
    };
    if obj.get("type").and_then(|v| v.as_str()) != Some("select") {
        return vec![];
    }
    let options = match obj.get("options").and_then(|v| v.as_array()) {
        Some(a) => a,
        None => return vec![],
    };
    let mut out = Vec::new();
    for entry in options {
        if let Some(entry_obj) = entry.as_object() {
            if entry_obj.contains_key("value") {
                if let Some(v) = entry_obj.get("value").and_then(|x| x.as_str()) {
                    out.push(v.to_owned());
                }
            } else if let Some(inner) = entry_obj.get("options").and_then(|x| x.as_array()) {
                for inner_entry in inner {
                    if let Some(inner_obj) = inner_entry.as_object()
                        && let Some(v) = inner_obj.get("value").and_then(|x| x.as_str())
                    {
                        out.push(v.to_owned());
                    }
                }
            }
        }
    }
    out
}

fn parse_modes_object(modes_val: &Value) -> Option<AcpSessionModeState> {
    let obj = modes_val.as_object()?;
    let current = obj.get("currentModeId").and_then(|v| v.as_str())?;
    let trimmed_current = js_trim(current);
    if trimmed_current.is_empty() {
        return None;
    }
    let available = obj.get("availableModes").and_then(|v| v.as_array())?;
    let mut modes = Vec::new();
    for m in available {
        let m_obj = m.as_object()?;
        let id = m_obj.get("id").and_then(|v| v.as_str())?;
        let name = m_obj.get("name").and_then(|v| v.as_str())?;
        let id_trim = js_trim(id);
        let name_trim = js_trim(name);
        if id_trim.is_empty() || name_trim.is_empty() {
            continue;
        }
        let desc = match m_obj.get("description") {
            Some(Value::String(s)) => {
                let t = js_trim(s);
                if t.is_empty() {
                    None
                } else {
                    Some(t.to_owned())
                }
            }
            _ => None,
        };
        modes.push(AcpSessionMode {
            id: id_trim.to_owned(),
            name: name_trim.to_owned(),
            description: desc,
        });
    }
    if modes.is_empty() {
        return None;
    }
    Some(AcpSessionModeState {
        current_mode_id: trimmed_current.to_owned(),
        available_modes: modes,
    })
}

fn modes_from_config_option(config_option: &Value) -> Option<AcpSessionModeState> {
    let obj = config_option.as_object()?;
    let current = obj.get("currentValue").and_then(|v| v.as_str())?;
    let trimmed_current = js_trim(current);
    if trimmed_current.is_empty() {
        return None;
    }
    let options = obj.get("options").and_then(|v| v.as_array())?;
    let mut modes = Vec::new();
    for entry in options {
        if let Some(entry_obj) = entry.as_object() {
            if entry_obj.contains_key("options") {
                if let Some(inner) = entry_obj.get("options").and_then(|v| v.as_array()) {
                    for inner_entry in inner {
                        if let Some(inner_obj) = inner_entry.as_object() {
                            let value = inner_obj.get("value").and_then(|v| v.as_str())?;
                            let name = inner_obj.get("name").and_then(|v| v.as_str())?;
                            let id_trim = js_trim(value);
                            let name_trim = js_trim(name);
                            if id_trim.is_empty() || name_trim.is_empty() {
                                continue;
                            }
                            let desc = match inner_obj.get("description") {
                                Some(Value::String(s)) => {
                                    let t = js_trim(s);
                                    if t.is_empty() {
                                        None
                                    } else {
                                        Some(t.to_owned())
                                    }
                                }
                                _ => None,
                            };
                            modes.push(AcpSessionMode {
                                id: id_trim.to_owned(),
                                name: name_trim.to_owned(),
                                description: desc,
                            });
                        }
                    }
                }
            } else {
                let value = entry_obj.get("value").and_then(|v| v.as_str())?;
                let name = entry_obj.get("name").and_then(|v| v.as_str())?;
                let id_trim = js_trim(value);
                let name_trim = js_trim(name);
                if id_trim.is_empty() || name_trim.is_empty() {
                    continue;
                }
                let desc = match entry_obj.get("description") {
                    Some(Value::String(s)) => {
                        let t = js_trim(s);
                        if t.is_empty() {
                            None
                        } else {
                            Some(t.to_owned())
                        }
                    }
                    _ => None,
                };
                modes.push(AcpSessionMode {
                    id: id_trim.to_owned(),
                    name: name_trim.to_owned(),
                    description: desc,
                });
            }
        }
    }
    if modes.is_empty() {
        return None;
    }
    Some(AcpSessionModeState {
        current_mode_id: trimmed_current.to_owned(),
        available_modes: modes,
    })
}

pub fn parse_session_mode_state(session_response: &Value) -> Option<AcpSessionModeState> {
    if let Some(modes_val) = session_response.get("modes")
        && modes_val.is_object()
        && let Some(state) = parse_modes_object(modes_val)
    {
        return Some(state);
    }
    let config_options = session_response
        .get("configOptions")
        .and_then(|v| v.as_array());
    if let Some(arr) = config_options {
        for opt in arr {
            let obj = match opt.as_object() {
                Some(o) => o,
                None => continue,
            };
            if obj.get("category").and_then(|v| v.as_str()) == Some("mode")
                && obj.get("type").and_then(|v| v.as_str()) == Some("select")
                && let Some(state) = modes_from_config_option(opt)
            {
                return Some(state);
            }
        }
    }
    None
}

fn is_valid_model_state_meta(meta: Option<&Value>) -> bool {
    matches!(meta, None | Some(Value::Object(_)) | Some(Value::Null))
}

pub fn session_model_state_from_initialize(initialize_result: &Value) -> Option<Value> {
    let meta = initialize_result.get("_meta")?.as_object()?;
    let model_state = meta.get("modelState")?;
    let obj = model_state.as_object()?;
    obj.get("currentModelId").and_then(|v| v.as_str())?;
    let available = obj.get("availableModels").and_then(|v| v.as_array())?;
    for item in available {
        let item_obj = item.as_object()?;
        item_obj.get("modelId").and_then(|v| v.as_str())?;
        item_obj.get("name").and_then(|v| v.as_str())?;
        if let Some(d) = item_obj.get("description")
            && !matches!(d, Value::String(_) | Value::Null)
        {
            return None;
        }
        if !is_valid_model_state_meta(item_obj.get("_meta")) {
            return None;
        }
    }
    if !is_valid_model_state_meta(obj.get("_meta")) {
        return None;
    }
    Some(model_state.clone())
}

fn is_valid_mode_state_meta(meta: Option<&Value>) -> bool {
    matches!(meta, None | Some(Value::Object(_)) | Some(Value::Null))
}

pub fn synthetic_load_session_response_from_initialize(initialize_result: &Value) -> Value {
    let mut out_map = serde_json::Map::new();
    let mut valid_mode_state: Option<Value> = None;

    if let Some(meta_obj) = initialize_result.get("_meta").and_then(|v| v.as_object())
        && let Some(mode_state) = meta_obj.get("modeState")
        && let Some(obj) = mode_state.as_object()
    {
        let current_ok = obj.get("currentModeId").and_then(|v| v.as_str()).is_some();
        let available_ok = obj
            .get("availableModes")
            .and_then(|v| v.as_array())
            .is_some_and(|arr| {
                arr.iter().all(|item| {
                    if let Some(item_obj) = item.as_object() {
                        let id_ok = item_obj.get("id").and_then(|v| v.as_str()).is_some();
                        let name_ok = item_obj.get("name").and_then(|v| v.as_str()).is_some();
                        if !id_ok || !name_ok {
                            return false;
                        }
                        if let Some(d) = item_obj.get("description")
                            && !matches!(d, Value::String(_) | Value::Null)
                        {
                            return false;
                        }
                        is_valid_mode_state_meta(item_obj.get("_meta"))
                    } else {
                        false
                    }
                })
            });
        let meta_ok = is_valid_mode_state_meta(obj.get("_meta"));
        if current_ok && available_ok && meta_ok {
            valid_mode_state = Some(mode_state.clone());
        }
    }

    if let Some(ms) = valid_mode_state {
        out_map.insert("modes".to_owned(), ms);
    }
    let mut inner_meta = serde_json::Map::new();
    inner_meta.insert(
        "t3SessionLoadReady".to_owned(),
        Value::String("replay_idle".to_owned()),
    );
    out_map.insert("_meta".to_owned(), Value::Object(inner_meta));
    Value::Object(out_map)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_mode_state() {
        let v = json!({"sessionId":"session-1","modes":{"currentModeId":" code ","availableModes":[{"id":" ask ","name":" Ask ","description":" Request approval "},{"id":" code ","name":" Code "}]},"configOptions":[]});
        let state = parse_session_mode_state(&v).unwrap();
        assert_eq!(state.current_mode_id, "code");
        assert_eq!(
            state.available_modes,
            vec![
                AcpSessionMode {
                    id: "ask".to_owned(),
                    name: "Ask".to_owned(),
                    description: Some("Request approval".to_owned())
                },
                AcpSessionMode {
                    id: "code".to_owned(),
                    name: "Code".to_owned(),
                    description: None
                }
            ]
        );

        let v = json!({"configOptions":[{"id":"mode","name":"Mode","category":"mode","type":"select","currentValue":"plan","options":[{"value":"code","name":"Code"},{"groupId":"g","name":"More","options":[{"value":"plan","name":"Plan","description":"  "}]}]}]});
        let state = parse_session_mode_state(&v).unwrap();
        assert_eq!(state.current_mode_id, "plan");
        assert_eq!(
            state.available_modes,
            vec![
                AcpSessionMode {
                    id: "code".to_owned(),
                    name: "Code".to_owned(),
                    description: None
                },
                AcpSessionMode {
                    id: "plan".to_owned(),
                    name: "Plan".to_owned(),
                    description: None
                }
            ]
        );

        assert!(
            parse_session_mode_state(
                &json!({"modes":{"currentModeId":"  ","availableModes":[{"id":"a","name":"A"}]}})
            )
            .is_none()
        );
        assert!(
            parse_session_mode_state(
                &json!({"modes":{"currentModeId":"a","availableModes":[{"id":" ","name":"A"}]}})
            )
            .is_none()
        );
        assert!(parse_session_mode_state(&json!({})).is_none());
    }

    #[test]
    fn synthetic() {
        let v = json!({"protocolVersion":1,"_meta":{"modeState":{"currentModeId":"code","availableModes":[{"id":"code","name":12}]}}});
        assert_eq!(
            synthetic_load_session_response_from_initialize(&v),
            json!({"_meta":{"t3SessionLoadReady":"replay_idle"}})
        );

        let mode_state = json!({"currentModeId":"code","availableModes":[{"id":"ask","name":"Ask","description":null},{"id":"code","name":"Code","description":"Edit files","_meta":null}],"_meta":null});
        let v = json!({"protocolVersion":1,"_meta":{"modeState": mode_state.clone()}});
        let resp = synthetic_load_session_response_from_initialize(&v);
        assert_eq!(
            resp,
            json!({"modes": mode_state, "_meta":{"t3SessionLoadReady":"replay_idle"}})
        );
        let parsed = parse_session_mode_state(&resp).unwrap();
        assert_eq!(parsed.current_mode_id, "code");
        assert_eq!(
            parsed.available_modes,
            vec![
                AcpSessionMode {
                    id: "ask".to_owned(),
                    name: "Ask".to_owned(),
                    description: None
                },
                AcpSessionMode {
                    id: "code".to_owned(),
                    name: "Code".to_owned(),
                    description: Some("Edit files".to_owned())
                }
            ]
        );
    }

    #[test]
    fn model_state() {
        let model_state = json!({"currentModelId":"grok-4.7","availableModels":[{"modelId":"grok-4.7","name":"Grok 4.7","description":null,"_meta":{"reasoningEfforts":[{"id":"high","default":true}]}},{"modelId":"grok-4.6","name":"Grok 4.6"}]});
        assert_eq!(
            session_model_state_from_initialize(
                &json!({"protocolVersion":1,"_meta":{"modelState": model_state.clone()}})
            ),
            Some(model_state.clone())
        );
        assert!(
            session_model_state_from_initialize(&json!({"protocolVersion":1,"_meta":{"modelState":{"currentModelId":"grok-4.7","availableModels":[{"modelId":"grok-4.7"}]}}}))
            .is_none()
        );
        assert!(session_model_state_from_initialize(
            &json!({"protocolVersion":1,"_meta":{"modelState":{"currentModelId":"grok-4.7","availableModels":[{"modelId":"grok-4.7","name":"Grok 4.7"}],"_meta":"not an object"}}})
        )
        .is_none());
    }

    #[test]
    fn config_options() {
        let opts = json!([{"id":"effort","name":"Effort","category":"thought_level","type":"select","currentValue":"high","options":[{"value":"low","name":"Low"},{"value":"high","name":"High"}]},{"id":" ","name":"Blank","category":"model","type":"select","currentValue":"x","options":[]},{"id":" model ","name":"Model","category":"model","type":"select","currentValue":"m1","options":[{"groupId":"a","name":"A","options":[{"value":"m1","name":"M1"},{"value":"m2","name":"M2"}]}]},{"id":"fast","name":"Fast","type":"boolean","currentValue":true}]);
        assert_eq!(
            find_model_config_option(Some(&opts))
                .unwrap()
                .get("id")
                .unwrap()
                .as_str()
                .unwrap(),
            " model "
        );
        assert_eq!(
            extract_model_config_id(&json!({"configOptions": opts.clone()})),
            Some("model".to_owned())
        );
        assert_eq!(
            find_session_config_option(Some(&opts), " effort ")
                .unwrap()
                .get("id")
                .unwrap()
                .as_str()
                .unwrap(),
            "effort"
        );
        assert!(find_session_config_option(Some(&opts), "").is_none());
        assert!(find_session_config_option(None, "effort").is_none());

        let first = &opts[0];
        assert_eq!(
            collect_session_config_option_values(first),
            vec!["low", "high"]
        );
        let third = &opts[2];
        assert_eq!(
            collect_session_config_option_values(third),
            vec!["m1", "m2"]
        );
        let fourth = &opts[3];
        assert_eq!(
            collect_session_config_option_values(fourth),
            Vec::<String>::new()
        );
    }

    #[test]
    fn trim() {
        assert_eq!(js_trim("\u{feff} a \n"), "a");
    }
}
