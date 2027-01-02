use std::collections::HashMap;

use crate::forge::source_control_gitlab::server_git_lab_cli::GitLabCliError;
use crate::server_pull_request_provider::{
    ProviderCheckLog, ProviderCheckReference, ProviderCheckRerun, tail_log_lines,
};

use super::git_lab_unknown_label_error::{GitLabPullRequestCli, GitLabPullRequestCliError};
use super::query::ApiInput;

const CHECK_LOG_MAX_BYTES: usize = 16 * 1024 * 1024;
const CHECK_IS_NOT_A_JOB: &str = "This check is not a GitLab job.";
const EMPTY_LOG: &str = "GitLab returned an empty log for this job.";
const LOG_TOO_LARGE: &str = "The log is larger than 16 MiB; this is its beginning.";

/// The API path of the job a stage check names: `<project id>/<job id>` from the pipeline query.
fn check_job_path(check: &ProviderCheckReference) -> Option<String> {
    let (project, job) = check.native_id.as_deref()?.split_once('/')?;
    (!project.is_empty()
        && !job.is_empty()
        && project.chars().all(|c| c.is_ascii_digit())
        && job.chars().all(|c| c.is_ascii_digit()))
    .then(|| format!("projects/{project}/jobs/{job}"))
}

impl GitLabPullRequestCli {
    pub async fn read_check_logs(
        &self,
        cwd: &str,
        host: Option<&str>,
        checks: &[ProviderCheckReference],
        tail_lines: usize,
    ) -> Result<Vec<ProviderCheckLog>, GitLabPullRequestCliError> {
        let mut logs = Vec::new();
        for check in checks {
            let Some(path) = check_job_path(check) else {
                logs.push(ProviderCheckLog {
                    name: check.name.clone(),
                    url: check.url.clone(),
                    log: None,
                    truncated: false,
                    detail: Some(CHECK_IS_NOT_A_JOB.to_owned()),
                });
                continue;
            };
            match self
                .api(ApiInput {
                    cwd,
                    host,
                    path: format!("{path}/trace"),
                    method: None,
                    stdin: None,
                    headers: Vec::new(),
                    max_output_bytes: Some(CHECK_LOG_MAX_BYTES),
                    timeout_ms: None,
                })
                .await
            {
                Ok(output) => {
                    if output.stdout.is_empty() {
                        logs.push(ProviderCheckLog {
                            name: check.name.clone(),
                            url: check.url.clone(),
                            log: None,
                            truncated: false,
                            detail: Some(EMPTY_LOG.to_owned()),
                        });
                        continue;
                    }
                    let (log, cut) = tail_log_lines(&output.stdout, tail_lines);
                    let truncated = cut || output.stdout_truncated;
                    logs.push(ProviderCheckLog {
                        name: check.name.clone(),
                        url: check.url.clone(),
                        log: Some(log),
                        truncated,
                        detail: output.stdout_truncated.then(|| LOG_TOO_LARGE.to_owned()),
                    });
                }
                Err(GitLabPullRequestCliError::Cli(GitLabCliError::Command(error))) => {
                    logs.push(ProviderCheckLog {
                        name: check.name.clone(),
                        url: check.url.clone(),
                        log: None,
                        truncated: false,
                        detail: Some(
                            error
                                .user_facing_detail
                                .clone()
                                .unwrap_or_else(|| error.detail().to_owned()),
                        ),
                    });
                }
                Err(error) => return Err(error),
            }
        }
        Ok(logs)
    }

    pub async fn rerun_checks(
        &self,
        cwd: &str,
        host: Option<&str>,
        checks: &[ProviderCheckReference],
    ) -> Result<Vec<ProviderCheckRerun>, GitLabPullRequestCliError> {
        let located: Vec<(&ProviderCheckReference, Option<String>)> = checks
            .iter()
            .map(|check| (check, check_job_path(check)))
            .collect();
        let mut paths: Vec<String> = Vec::new();
        for (_, path) in &located {
            if let Some(path) = path
                && !paths.contains(path)
            {
                paths.push(path.clone());
            }
        }
        let mut outcomes: HashMap<String, Option<String>> = HashMap::new();
        for path in paths {
            let detail = match self
                .api(ApiInput {
                    cwd,
                    host,
                    path: format!("{path}/retry"),
                    method: Some("POST"),
                    stdin: None,
                    headers: Vec::new(),
                    max_output_bytes: None,
                    timeout_ms: None,
                })
                .await
            {
                Ok(_) => None,
                Err(GitLabPullRequestCliError::Cli(GitLabCliError::Command(error))) => Some(
                    error
                        .user_facing_detail
                        .clone()
                        .unwrap_or_else(|| error.detail().to_owned()),
                ),
                Err(error) => return Err(error),
            };
            outcomes.insert(path, detail);
        }
        Ok(located
            .into_iter()
            .map(|(check, path)| {
                let detail = match path {
                    None => Some(CHECK_IS_NOT_A_JOB.to_owned()),
                    Some(path) => outcomes.remove(&path).unwrap_or(None),
                };
                ProviderCheckRerun {
                    name: check.name.clone(),
                    rerun: detail.is_none(),
                    detail,
                }
            })
            .collect())
    }
}
