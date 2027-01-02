use serde::Deserialize;
use serde_json::{Value, json};

use crate::server_pull_request_utils::trim_optional_string;

#[derive(Debug, Clone, Deserialize)]
struct RawCommit {
    hash: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawSelector {
    #[serde(rename = "type")]
    kind: Option<String>,
    pattern: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawPullRequestRef {
    id: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawTarget {
    #[serde(rename = "type")]
    kind: Option<String>,
    ref_type: Option<String>,
    ref_name: Option<String>,
    source: Option<String>,
    destination: Option<String>,
    commit: Option<RawCommit>,
    destination_commit: Option<RawCommit>,
    pullrequest: Option<RawPullRequestRef>,
    selector: Option<RawSelector>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawState {
    name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawPipeline {
    uuid: String,
    state: Option<RawState>,
    has_variables: Option<bool>,
    target: Option<RawTarget>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawPage {
    #[serde(default)]
    values: Vec<Value>,
    next: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawStepResult {
    name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawStepState {
    result: Option<RawStepResult>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawStep {
    uuid: String,
    name: Option<String>,
    started_on: Option<String>,
    state: Option<RawStepState>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitbucketPipeline {
    pub uuid: String,
    /// The commit it built.
    pub commit: Option<String>,
    pub completed: bool,
    /// The "Run a pipeline" body that starts it again; null when that would not repeat this run.
    pub rerun_body: Option<String>,
}

fn rerun_target(raw: Option<&RawTarget>) -> Option<Value> {
    let raw = raw?;
    let commit = trim_optional_string(
        raw.commit
            .as_ref()
            .and_then(|commit| commit.hash.as_deref()),
    )?;
    let selector_type = trim_optional_string(raw.selector.as_ref().and_then(|s| s.kind.as_deref()));
    let pattern = trim_optional_string(raw.selector.as_ref().and_then(|s| s.pattern.as_deref()));
    let custom = (selector_type.as_deref() == Some("custom"))
        .then(|| {
            pattern
                .clone()
                .map(|pattern| json!({"type": "custom", "pattern": pattern}))
        })
        .flatten();
    let selector = |selector_type: &str| {
        let mut selector = json!({ "type": selector_type });
        if let Some(pattern) = &pattern {
            selector["pattern"] = json!(pattern);
        }
        selector
    };
    match raw.kind.as_deref() {
        Some("pipeline_pullrequest_target") => {
            let source = trim_optional_string(raw.source.as_deref())?;
            let destination = trim_optional_string(raw.destination.as_deref())?;
            let destination_commit = trim_optional_string(
                raw.destination_commit
                    .as_ref()
                    .and_then(|commit| commit.hash.as_deref()),
            )?;
            let pull_request = raw.pullrequest.as_ref().and_then(|pr| pr.id)?;
            let selector_type = selector_type?;
            Some(json!({
                "type": raw.kind,
                "source": source,
                "destination": destination,
                "destination_commit": { "hash": destination_commit },
                "commit": { "hash": commit },
                "pullrequest": { "id": pull_request.to_string() },
                "selector": selector(&selector_type),
            }))
        }
        Some("pipeline_ref_target") => {
            let ref_type = trim_optional_string(raw.ref_type.as_deref())?;
            let ref_name = trim_optional_string(raw.ref_name.as_deref())?;
            let mut target = json!({
                "type": raw.kind,
                "ref_type": ref_type,
                "ref_name": ref_name,
                "commit": { "type": "commit", "hash": commit },
            });
            if let Some(custom) = custom {
                target["selector"] = custom;
            }
            Some(target)
        }
        Some("pipeline_commit_target") => {
            let custom = custom?;
            Some(json!({
                "type": raw.kind,
                "commit": { "type": "commit", "hash": commit },
                "selector": custom,
            }))
        }
        _ => None,
    }
}

pub fn decode_pipeline_json(raw: &str) -> Result<BitbucketPipeline, String> {
    let pipeline: RawPipeline = serde_json::from_str(raw).map_err(|error| error.to_string())?;
    // A secured variable reads back empty, so a run that had variables cannot be repeated.
    let target = if pipeline.has_variables == Some(true) {
        None
    } else {
        rerun_target(pipeline.target.as_ref())
    };
    Ok(BitbucketPipeline {
        uuid: pipeline.uuid,
        commit: trim_optional_string(
            pipeline
                .target
                .as_ref()
                .and_then(|target| target.commit.as_ref())
                .and_then(|commit| commit.hash.as_deref()),
        ),
        completed: trim_optional_string(pipeline.state.as_ref().and_then(|s| s.name.as_deref()))
            .is_some_and(|name| name.to_uppercase() == "COMPLETED"),
        rerun_body: target.map(|target| json!({ "target": target }).to_string()),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitbucketPipelineStep {
    pub uuid: String,
    pub name: String,
    /// False for a step that is waiting, or that Bitbucket passed over.
    pub ran: bool,
    pub failed: bool,
}

pub fn decode_pipeline_steps_json(
    raw: &str,
) -> Result<(Vec<BitbucketPipelineStep>, Option<String>), String> {
    let page: RawPage = serde_json::from_str(raw).map_err(|error| error.to_string())?;
    let mut steps = Vec::new();
    for entry in page.values {
        let Ok(step) = serde_json::from_value::<RawStep>(entry) else {
            continue;
        };
        let result = trim_optional_string(
            step.state
                .as_ref()
                .and_then(|state| state.result.as_ref())
                .and_then(|result| result.name.as_deref()),
        )
        .map(|name| name.to_uppercase());
        // Bitbucket dates a step it passed over too: NOT_RUN after a failure, SKIPPED by its condition.
        let ran = trim_optional_string(step.started_on.as_deref()).is_some()
            && result.as_deref() != Some("NOT_RUN")
            && result.as_deref() != Some("SKIPPED");
        steps.push(BitbucketPipelineStep {
            uuid: step.uuid,
            name: trim_optional_string(step.name.as_deref())
                .unwrap_or_else(|| "Unnamed step".to_owned()),
            ran,
            // Bitbucket sends results its API reference leaves out, so only its failures count as one.
            failed: ran && matches!(result.as_deref(), Some("FAILED" | "ERROR")),
        });
    }
    Ok((steps, trim_optional_string(page.next.as_deref())))
}
