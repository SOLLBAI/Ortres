#![allow(dead_code)]

//! Ported from `apps/server/src/vcs/VcsProjectConfig.ts`.

use std::fmt;
use std::io;
use std::path::Path;
use std::sync::Mutex;

use serde_json::{Value, json};

use crate::lenient_json::strip_lenient_json;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProjectVcsConfig {
    vcs: Option<ProjectVcsConfigVcs>,
    vcs_kind: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct ProjectVcsConfigVcs {
    kind: Option<String>,
}

pub type ProjectVcsConfigFile = ProjectVcsConfig;

#[derive(Debug, Clone, Copy, Default)]
pub struct ProjectVcsConfigJson;

impl ProjectVcsConfigJson {
    fn decode(raw: &str) -> Result<ProjectVcsConfigFile, String> {
        let stripped = strip_lenient_json(raw);
        let parsed: Value =
            serde_json::from_str(&stripped).map_err(|error| format!("SchemaError: {error}"))?;
        let Some(object) = parsed.as_object() else {
            return Err("SchemaError".to_owned());
        };
        let vcs = match object.get("vcs") {
            None => None,
            Some(Value::Object(vcs_object)) => {
                let kind = match vcs_object.get("kind") {
                    None => None,
                    Some(Value::String(kind)) if is_vcs_driver_kind(kind) => Some(kind.clone()),
                    Some(_) => return Err(format!("SchemaError: vcs.{}", "kind")),
                };
                Some(ProjectVcsConfigVcs { kind })
            }
            Some(_) => return Err(format!("SchemaError: {}", "vcs")),
        };
        let vcs_kind = match object.get("vcsKind") {
            None => None,
            Some(Value::String(kind)) if is_vcs_driver_kind(kind) => Some(kind.clone()),
            Some(_) => return Err(format!("SchemaError: {}", "vcsKind")),
        };
        Ok(ProjectVcsConfig { vcs, vcs_kind })
    }
}

fn is_vcs_driver_kind(value: &str) -> bool {
    matches!(value, "git" | "jj" | "unknown")
}

pub fn decode_project_vcs_config_json(raw: &str) -> Result<ProjectVcsConfigFile, String> {
    ProjectVcsConfigJson::decode(raw)
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VcsProjectConfigResolveInput {
    pub cwd: String,
    pub requested_kind: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VcsProjectConfigError {
    pub operation: String,
    pub cwd: String,
    pub config_path: String,
    pub cause: String,
}

impl VcsProjectConfigError {
    pub fn tag(&self) -> &'static str {
        "VcsProjectConfigError"
    }

    pub fn message(&self) -> String {
        format!(
            "Failed to {} VCS project config at {}.",
            self.operation, self.config_path
        )
    }
}

impl fmt::Display for VcsProjectConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for VcsProjectConfigError {}

pub struct VcsProjectConfig {
    warnings: Mutex<Vec<Value>>,
}

pub fn configured_kind(config: &ProjectVcsConfigFile) -> String {
    config
        .vcs
        .as_ref()
        .and_then(|vcs| vcs.kind.clone())
        .or_else(|| config.vcs_kind.clone())
        .unwrap_or_else(|| "auto".to_owned())
}

pub fn log_vcs_project_config_error(error: &VcsProjectConfigError) -> Value {
    json!({
        "_tag": error.tag(),
        "operation": error.operation,
        "cwd": error.cwd,
        "configPath": error.config_path,
        "cause": error.cause,
        "message": error.message(),
        "errorTag": error.tag(),
    })
}

fn path_dirname(path_value: &str) -> String {
    if path_value.is_empty() || path_value == "." {
        return ".".to_owned();
    }
    let path = Path::new(path_value);
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_string_lossy().into_owned(),
        Some(_) => ".".to_owned(),
        None => path_value.to_owned(),
    }
}

fn path_exists(candidate: &str) -> Result<bool, io::Error> {
    match std::fs::metadata(candidate) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

impl VcsProjectConfig {
    fn warn(&self, error: &VcsProjectConfigError) {
        if let Ok(mut warnings) = self.warnings.lock() {
            warnings.push(log_vcs_project_config_error(error));
        }
    }

    fn find_config_path(&self, cwd: &str) -> Option<String> {
        let mut current = cwd.to_owned();
        loop {
            let candidate = Path::new(&current)
                .join(".t3code")
                .join("vcs.json")
                .to_string_lossy()
                .into_owned();
            let exists = match path_exists(&candidate) {
                Ok(exists) => exists,
                Err(cause) => {
                    let error = VcsProjectConfigError {
                        operation: "inspect".to_owned(),
                        cwd: cwd.to_owned(),
                        config_path: candidate.clone(),
                        cause: cause.to_string(),
                    };
                    self.warn(&error);
                    false
                }
            };
            if exists {
                return Some(candidate);
            }
            let parent = path_dirname(&current);
            if parent == current {
                return None;
            }
            current = parent;
        }
    }

    fn read_configured_kind(
        &self,
        cwd: &str,
        config_path: &str,
    ) -> Result<String, VcsProjectConfigError> {
        let raw = std::fs::read_to_string(config_path).map_err(|cause| VcsProjectConfigError {
            operation: "read".to_owned(),
            cwd: cwd.to_owned(),
            config_path: config_path.to_owned(),
            cause: cause.to_string(),
        })?;
        let parsed =
            decode_project_vcs_config_json(&raw).map_err(|cause| VcsProjectConfigError {
                operation: "decode".to_owned(),
                cwd: cwd.to_owned(),
                config_path: config_path.to_owned(),
                cause,
            })?;
        Ok(configured_kind(&parsed))
    }

    pub fn resolve_kind(&self, input: &VcsProjectConfigResolveInput) -> String {
        if let Some(requested_kind) = input.requested_kind.as_deref()
            && requested_kind != "auto"
        {
            return requested_kind.to_owned();
        }
        match self.find_config_path(&input.cwd) {
            None => "auto".to_owned(),
            Some(config_path) => match self.read_configured_kind(&input.cwd, &config_path) {
                Ok(kind) => kind,
                Err(error) => {
                    self.warn(&error);
                    "auto".to_owned()
                }
            },
        }
    }
}

pub fn make() -> VcsProjectConfig {
    VcsProjectConfig {
        warnings: Mutex::new(Vec::new()),
    }
}

pub fn layer() -> VcsProjectConfig {
    make()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn discovers_config_from_nested_workspaces_and_returns_configured_kind()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let config_dir = root.path().join(".t3code");
        let nested = root.path().join("packages").join("app");
        std::fs::create_dir_all(&config_dir)?;
        std::fs::create_dir_all(&nested)?;
        std::fs::write(config_dir.join("vcs.json"), r#"{"vcs":{"kind":"jj"}}"#)?;

        let config = make();
        let input = VcsProjectConfigResolveInput {
            cwd: nested.to_string_lossy().into_owned(),
            requested_kind: None,
        };
        let kind = config.resolve_kind(&input);
        assert_eq!(kind, "jj");
        Ok(())
    }

    #[test]
    fn continues_to_parent_configs_after_a_candidate_inspect_failure()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let config_dir = root.path().join(".t3code");
        let cwd = root.path().join("invalid\0child");
        std::fs::create_dir_all(&config_dir)?;
        std::fs::write(config_dir.join("vcs.json"), r#"{"vcs":{"kind":"jj"}}"#)?;

        let cwd_string = cwd.to_string_lossy().into_owned();
        let config = make();
        let input = VcsProjectConfigResolveInput {
            cwd: cwd_string.clone(),
            requested_kind: None,
        };
        let kind = config.resolve_kind(&input);
        assert_eq!(kind, "jj");

        let failed_candidate = cwd
            .join(".t3code")
            .join("vcs.json")
            .to_string_lossy()
            .into_owned();
        let Ok(warnings) = config.warnings.lock() else {
            return Ok(());
        };
        assert_eq!(warnings.len(), 1);
        let first = &warnings[0];
        assert_eq!(first["_tag"], json!("VcsProjectConfigError"));
        assert_eq!(first["operation"], json!("inspect"));
        assert_eq!(first["cwd"], json!(cwd_string));
        assert_eq!(first["configPath"], json!(failed_candidate));
        assert_eq!(first["errorTag"], json!("VcsProjectConfigError"));
        assert_eq!(
            first["message"],
            json!(format!(
                "Failed to inspect VCS project config at {failed_candidate}."
            ))
        );
        Ok(())
    }

    #[test]
    fn falls_back_to_auto_when_config_json_is_malformed() -> Result<(), Box<dyn std::error::Error>>
    {
        let root = tempdir()?;
        let config_dir = root.path().join(".t3code");
        std::fs::create_dir_all(&config_dir)?;
        std::fs::write(config_dir.join("vcs.json"), "{not json")?;

        let cwd = root.path().to_string_lossy().into_owned();
        let config = make();
        let input = VcsProjectConfigResolveInput {
            cwd: cwd.clone(),
            requested_kind: None,
        };
        let kind = config.resolve_kind(&input);
        assert_eq!(kind, "auto");

        let failed_path = config_dir.join("vcs.json").to_string_lossy().into_owned();
        let Ok(warnings) = config.warnings.lock() else {
            return Ok(());
        };
        assert_eq!(warnings.len(), 1);
        let first = &warnings[0];
        assert_eq!(first["_tag"], json!("VcsProjectConfigError"));
        assert_eq!(first["operation"], json!("decode"));
        assert_eq!(first["cwd"], json!(cwd));
        assert_eq!(first["configPath"], json!(failed_path));
        assert_eq!(first["errorTag"], json!("VcsProjectConfigError"));
        assert_eq!(
            first["message"],
            json!(format!(
                "Failed to decode VCS project config at {failed_path}."
            ))
        );
        assert!(
            first["cause"]
                .as_str()
                .is_some_and(|cause| cause.contains("SchemaError"))
        );
        Ok(())
    }
}
