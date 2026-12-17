use serde_json::Value;

fn array_or_empty(value: Option<&Value>) -> Vec<Value> {
    match value {
        Some(Value::Array(items)) => items.clone(),
        _ => Vec::new(),
    }
}

fn default_scripts(settings: &Value) -> Vec<Value> {
    array_or_empty(settings.get("defaultProjectScripts"))
}

/// `settings` holds `defaultProjectScripts`, `projectScriptOverrides`, `projectSettingsOverrides`,
/// `projectSettingsFolded`.
pub fn resolve_project_scripts(
    settings: &Value,
    project_id: &str,
    project_scripts: &[Value],
) -> Vec<Value> {
    if let Some(project_overrides) = settings
        .get("projectSettingsOverrides")
        .and_then(Value::as_object)
        && let Some(override_project) = project_overrides.get(project_id).and_then(Value::as_object)
        && let Some(override_scripts) = override_project.get("defaultProjectScripts")
    {
        return array_or_empty(Some(override_scripts));
    }
    if settings
        .get("projectSettingsFolded")
        .and_then(Value::as_bool)
        == Some(true)
    {
        return default_scripts(settings);
    }
    let legacy = settings
        .get("projectScriptOverrides")
        .and_then(Value::as_object)
        .and_then(|overrides| overrides.get(project_id));
    match legacy {
        None => {
            if project_scripts.is_empty() {
                default_scripts(settings)
            } else {
                project_scripts.to_vec()
            }
        }
        Some(Value::Null) => default_scripts(settings),
        Some(Value::Array(items)) => items.clone(),
        Some(_) => Vec::new(),
    }
}

pub fn project_script_cwd(project_cwd: &str, worktree_path: Option<&str>) -> String {
    worktree_path.unwrap_or(project_cwd).to_owned()
}

/// Ordered pairs, like the TypeScript object's keys.
pub fn project_script_runtime_env(
    project_cwd: &str,
    worktree_path: Option<&str>,
    extra_env: Option<&[(String, String)]>,
) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> =
        vec![("ORTRES_PROJECT_ROOT".to_owned(), project_cwd.to_owned())];
    if let Some(worktree_path) = worktree_path.filter(|path| !path.is_empty()) {
        env.push(("ORTRES_WORKTREE_PATH".to_owned(), worktree_path.to_owned()));
    }
    if let Some(extra_env) = extra_env {
        for (name, value) in extra_env {
            match env.iter_mut().find(|(existing, _)| existing == name) {
                Some((_, existing_value)) => *existing_value = value.clone(),
                None => env.push((name.clone(), value.clone())),
            }
        }
    }
    env
}

pub fn setup_project_script(scripts: &[Value]) -> Option<Value> {
    scripts
        .iter()
        .find(|script| script.get("runOnWorktreeCreate").and_then(Value::as_bool) == Some(true))
        .cloned()
}

pub fn settle_project_script(scripts: &[Value]) -> Option<Value> {
    scripts
        .iter()
        .find(|script| script.get("runOnSettle").and_then(Value::as_bool) == Some(true))
        .cloned()
}

pub fn project_script_terminal_input(command: &str) -> String {
    format!(" {command}\r")
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn script(id: &str) -> Value {
        json!({
            "id": id,
            "name": id,
            "command": "c",
            "icon": "play",
            "runOnWorktreeCreate": false
        })
    }

    fn extra(id: &str, key: &str, value: Value) -> Value {
        let mut item = script(id);
        if let Value::Object(map) = &mut item {
            map.insert(key.to_owned(), value);
        }
        item
    }

    fn ids(scripts: &[Value]) -> Vec<String> {
        scripts
            .iter()
            .filter_map(|script| script.get("id").and_then(Value::as_str))
            .map(str::to_owned)
            .collect()
    }

    fn base_settings() -> Value {
        json!({
            "defaultProjectScripts": [script("a")],
            "projectScriptOverrides": {},
            "projectSettingsOverrides": {},
            "projectSettingsFolded": false
        })
    }

    fn pairs(values: &[(&str, &str)]) -> Vec<(String, String)> {
        values
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn resolves_project_scripts() {
        let project = [script("c")];
        let mut settings = base_settings();
        settings["projectSettingsOverrides"] =
            json!({"p": {"defaultProjectScripts": [script("b")]}});
        assert_eq!(
            ids(&resolve_project_scripts(&settings, "p", &project)),
            ["b"]
        );

        let mut settings = base_settings();
        settings["projectSettingsOverrides"] = json!({"p": {"defaultProjectScripts": []}});
        assert_eq!(
            ids(&resolve_project_scripts(&settings, "p", &project)),
            Vec::<String>::new()
        );

        let mut settings = base_settings();
        settings["projectSettingsFolded"] = json!(true);
        settings["projectScriptOverrides"] = json!({"p": [script("b")]});
        assert_eq!(
            ids(&resolve_project_scripts(&settings, "p", &project)),
            ["a"]
        );

        let mut settings = base_settings();
        settings["projectScriptOverrides"] = json!({"p": null});
        assert_eq!(
            ids(&resolve_project_scripts(&settings, "p", &project)),
            ["a"]
        );

        let mut settings = base_settings();
        settings["projectScriptOverrides"] = json!({"p": [script("b"), script("a")]});
        assert_eq!(
            ids(&resolve_project_scripts(&settings, "p", &project)),
            ["b", "a"]
        );

        assert_eq!(
            ids(&resolve_project_scripts(&base_settings(), "p", &[])),
            ["a"]
        );
        assert_eq!(
            ids(&resolve_project_scripts(&base_settings(), "p", &project)),
            ["c"]
        );

        let mut settings = base_settings();
        settings["projectSettingsOverrides"] = json!({"p": {}});
        assert_eq!(
            ids(&resolve_project_scripts(&settings, "p", &project)),
            ["c"]
        );

        let mut settings = base_settings();
        settings["projectScriptOverrides"] = json!({"p": []});
        assert_eq!(
            ids(&resolve_project_scripts(&settings, "p", &project)),
            Vec::<String>::new()
        );
    }

    #[test]
    fn resolves_cwd_env_and_scripts() {
        assert_eq!(project_script_cwd("/p", None), "/p");
        assert_eq!(project_script_cwd("/p", Some("/w")), "/w");
        assert_eq!(project_script_cwd("/p", Some("")), "");

        assert_eq!(
            project_script_runtime_env("/p", None, None),
            pairs(&[("ORTRES_PROJECT_ROOT", "/p")])
        );
        assert_eq!(
            project_script_runtime_env("/p", Some("/w"), None),
            pairs(&[
                ("ORTRES_PROJECT_ROOT", "/p"),
                ("ORTRES_WORKTREE_PATH", "/w")
            ])
        );
        let extra_env = pairs(&[("A", "1"), ("ORTRES_PROJECT_ROOT", "/o")]);
        assert_eq!(
            project_script_runtime_env("/p", Some(""), Some(&extra_env)),
            pairs(&[("ORTRES_PROJECT_ROOT", "/o"), ("A", "1")])
        );
        let extra_env = pairs(&[("Z", "z")]);
        assert_eq!(
            project_script_runtime_env("/p", Some("/w"), Some(&extra_env)),
            pairs(&[
                ("ORTRES_PROJECT_ROOT", "/p"),
                ("ORTRES_WORKTREE_PATH", "/w"),
                ("Z", "z")
            ])
        );

        let b = extra("b", "runOnWorktreeCreate", json!(true));
        let c = extra("c", "runOnWorktreeCreate", json!(true));
        assert_eq!(setup_project_script(&[script("a"), b.clone(), c]), Some(b));
        assert_eq!(setup_project_script(&[script("a")]), None);

        let b = extra("b", "runOnSettle", json!(true));
        assert_eq!(
            settle_project_script(&[extra("a", "runOnSettle", json!(false)), b.clone()]),
            Some(b)
        );
        assert_eq!(settle_project_script(&[script("a")]), None);

        assert_eq!(project_script_terminal_input("npm test"), " npm test\r");
        assert_eq!(project_script_terminal_input("a\nb"), " a\nb\r");
    }
}
