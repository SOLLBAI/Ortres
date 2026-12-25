//! `SourceControlRepositoryService.ts`, lines 451-656: the clone's HTTPS retry, discarding a
//! partial clone and publishing.

use std::time::Duration;

use ortres_shared::js_text::js_trim;
use serde_json::Value;

use super::{
    CloneInput, CloneOptions, CloneProgress, CloneRepositoryResult, GitCommand, RepositoryFailure,
    SourceControlRepositoryService, generic_failure, https_fallback_url, is_ssh_rejection,
    provider_failure, redact_remote_url, repository_failure, select_remote_url, to_repository_info,
};
use crate::project::project_clone_tracker::{
    BoxFuture, CloneRepositoryRequest, PreparedProjectClone, ProjectCloneProgressCallback,
    ProjectCloneRepository, ProjectCloneStartInput, SourceControlCloneProtocol,
    SourceControlRepositoryError, SourceControlRepositoryInfo, progress_from_git_line,
};
use crate::server_source_control_provider::{
    CreateRepositoryInput, SourceControlRepositoryCloneUrls,
};

const UNKNOWN: &str = "unknown";

#[derive(Debug, Clone, Default)]
pub struct PublishInput {
    pub cwd: String,
    pub provider: String,
    pub repository: String,
    pub visibility: String,
    pub remote_name: Option<String>,
    pub protocol: Option<SourceControlCloneProtocol>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishResult {
    pub repository: SourceControlRepositoryInfo,
    pub remote_name: String,
    pub remote_url: String,
    pub branch: String,
    /// `"remote_added"` or `"pushed"`.
    pub status: &'static str,
}

/// The remote already exists after a push failure; advise fixing access and pushing. Fixed text
/// and provider URLs only, because git's stderr can expose credentials.
fn publish_push_failure_detail(
    urls: &SourceControlRepositoryCloneUrls,
    remote_name: &str,
    remote_url: &str,
    reason: Option<&str>,
) -> String {
    let created = format!(
        "Created {} and added it as remote \"{remote_name}\", but the push failed",
        urls.name_with_owner
    );
    let switch_to_https = format!("git remote set-url {remote_name} {}", urls.url);
    match reason {
        Some("authentication_failed") if remote_url == urls.ssh_url => format!(
            "{created} because SSH authentication was rejected. Add an SSH key to your account, or switch the remote to HTTPS with \"{switch_to_https}\", then push again."
        ),
        Some("authentication_failed") => format!(
            "{created} because Git could not authenticate. Check your Git credentials, then push again."
        ),
        Some("host_key_unverified") => format!(
            "{created} because the host's SSH key is not trusted yet. Verify it by connecting once with ssh, or switch the remote to HTTPS with \"{switch_to_https}\", then push again."
        ),
        _ => format!("{created}. Fix the problem, then push again."),
    }
}

impl SourceControlRepositoryService {
    pub async fn clone_repository(
        &self,
        input: &CloneInput,
        options: &CloneOptions,
    ) -> Result<CloneRepositoryResult, RepositoryFailure> {
        let prepared = self.prepare_clone(input).await?;
        let provider = input.provider.as_deref().unwrap_or(UNKNOWN);
        let https_url = https_fallback_url(
            input.protocol,
            &prepared.clone_url,
            prepared.repository.as_ref(),
        );
        let first = self
            .run_clone(
                provider,
                &prepared.destination_path,
                &prepared.clone_url,
                options,
            )
            .await;
        let remote_url = match (first, https_url) {
            (Ok(()), _) => prepared.remote_url.clone(),
            (Err(ssh), Some(https_url)) if is_ssh_rejection(ssh.cause.as_ref()) => {
                self.run_clone(provider, &prepared.destination_path, &https_url, options)
                    .await
                    .map_err(|https| {
                        repository_failure(
                            "cloneRepository",
                            &ssh.error.provider,
                            format!(
                                "{} Cloning over HTTPS instead also failed: {}",
                                ssh.error.detail, https.error.detail
                            ),
                            https.cause,
                        )
                    })?;
                redact_remote_url(&https_url)
            }
            (Err(error), _) => return Err(error),
        };
        // A ref list read while the clone ran saw an unborn HEAD and no refs.
        self.git
            .invalidate_refs(prepared.destination_path.clone())
            .await;
        Ok(CloneRepositoryResult {
            cwd: prepared.destination_path,
            remote_url,
            repository: prepared.repository,
        })
    }

    pub async fn discard_clone(&self, destination_path: &str) -> Result<(), RepositoryFailure> {
        let normalized = self.normalize_destination_path(destination_path, "discardClone")?;
        // Only .git-bearing partial clones may be deleted; other files arrived after the
        // empty-directory check. A missing destination is already discarded.
        let entries = async {
            let mut names = Vec::new();
            let mut entries = tokio::fs::read_dir(&normalized).await?;
            while let Some(entry) = entries.next_entry().await? {
                names.push(entry.file_name());
            }
            std::io::Result::Ok(names)
        };
        let entries = match entries.await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => {
                return Err(repository_failure(
                    "discardClone",
                    UNKNOWN,
                    "The clone destination could not be inspected.",
                    Some(Value::String(error.to_string())),
                ));
            }
        };
        if !entries.is_empty() && !entries.iter().any(|name| name == ".git") {
            return Err(repository_failure(
                "discardClone",
                UNKNOWN,
                "Destination path contains files that are not from the clone.",
                None,
            ));
        }
        // Keep the workspace directory after removing partial contents; retry while an
        // interrupted git closes its files.
        let mut retries = 5;
        loop {
            let replaced = async {
                match tokio::fs::remove_dir_all(&normalized).await {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                        return Err(error);
                    }
                    _ => {}
                }
                tokio::fs::create_dir_all(&normalized).await
            };
            match replaced.await {
                Ok(()) => return Ok(()),
                Err(error) if retries == 0 => {
                    return Err(repository_failure(
                        "discardClone",
                        UNKNOWN,
                        "The partial clone could not be removed.",
                        Some(Value::String(error.to_string())),
                    ));
                }
                Err(_) => {
                    retries -= 1;
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    }

    pub async fn publish_repository(
        &self,
        input: &PublishInput,
    ) -> Result<PublishResult, RepositoryFailure> {
        const OPERATION: &str = "publishRepository";
        let kind = input.provider.as_str();
        Self::concrete_provider(OPERATION, kind)?;
        let provider = (self.providers)(kind);
        let urls = provider
            .create_repository(CreateRepositoryInput {
                cwd: input.cwd.clone(),
                repository: js_trim(&input.repository).to_owned(),
                visibility: input.visibility.clone(),
            })
            .await
            .map_err(|cause| provider_failure(OPERATION, kind, cause))?;
        let remote_url = select_remote_url(&urls.url, &urls.ssh_url, input.protocol);
        let preferred = input
            .remote_name
            .as_deref()
            .map(js_trim)
            .filter(|name| !name.is_empty())
            .unwrap_or("origin");
        let remote_name = self
            .git
            .ensure_remote(input.cwd.clone(), preferred.to_owned(), remote_url.clone())
            .await
            .map_err(|cause| generic_failure(OPERATION, kind, cause))?;
        let repository = to_repository_info(kind, urls.clone());

        // An empty repository cannot push HEAD; the remote already exists, so say so.
        let head_check = GitCommand::new(
            "SourceControlRepositoryService.publishRepository.headCheck",
            &input.cwd,
            &["rev-parse", "--verify", "HEAD"],
        );
        if self.git.execute(head_check).await.is_err() {
            let branch = self
                .git
                .status_branch(input.cwd.clone())
                .await
                .ok()
                .flatten();
            return Ok(PublishResult {
                repository,
                remote_name,
                remote_url,
                branch: branch.unwrap_or_else(|| "main".to_owned()),
                status: "remote_added",
            });
        }

        let push = |push_url: String| {
            let pushed = self
                .git
                .push_current_branch(input.cwd.clone(), remote_name.clone());
            let (urls, remote_name) = (&urls, &remote_name);
            async move {
                match pushed.await {
                    Ok(branch) => Ok((branch, push_url)),
                    Err(cause) => {
                        let reason = cause["reason"].as_str();
                        let detail =
                            publish_push_failure_detail(urls, remote_name, &push_url, reason);
                        Err(repository_failure(OPERATION, kind, detail, Some(cause)))
                    }
                }
            }
        };
        // Like clone, an auto-selected SSH remote switches to HTTPS when SSH is refused;
        // otherwise the remote keeps failing every later fetch and push.
        let can_switch =
            input.protocol != Some(SourceControlCloneProtocol::Ssh) && remote_url == urls.ssh_url;
        let (branch, remote_url) = match push(remote_url.clone()).await {
            Err(ssh) if can_switch && is_ssh_rejection(ssh.cause.as_ref()) => {
                let switch = GitCommand::new(
                    "SourceControlRepositoryService.publishRepository.switchToHttps",
                    &input.cwd,
                    &["remote", "set-url", &remote_name, &urls.url],
                );
                if self.git.execute(switch).await.is_err() {
                    return Err(ssh);
                }
                push(urls.url.clone()).await?
            }
            pushed => pushed?,
        };
        Ok(PublishResult {
            repository,
            remote_name,
            remote_url,
            branch,
            status: "pushed",
        })
    }
}

/// What the project clone tracker runs: no deadline, as it has progress and Cancel.
impl ProjectCloneRepository for SourceControlRepositoryService {
    fn prepare_clone(
        &self,
        input: ProjectCloneStartInput,
    ) -> BoxFuture<Result<PreparedProjectClone, SourceControlRepositoryError>> {
        let service = self.clone();
        Box::pin(async move {
            let input = CloneInput {
                provider: input.provider,
                repository: input.repository,
                remote_url: input.remote_url,
                destination_path: input.destination_path,
                protocol: input.protocol,
            };
            SourceControlRepositoryService::prepare_clone(&service, &input)
                .await
                .map_err(|failure| failure.error)
        })
    }

    fn clone_repository(
        &self,
        request: CloneRepositoryRequest,
        on_progress: ProjectCloneProgressCallback,
    ) -> BoxFuture<Result<CloneRepositoryResult, SourceControlRepositoryError>> {
        let service = self.clone();
        Box::pin(async move {
            let input = CloneInput {
                remote_url: Some(request.remote_url),
                destination_path: request.destination_path,
                protocol: Some(request.protocol),
                ..CloneInput::default()
            };
            let on_progress: CloneProgress = std::sync::Arc::new(move |line| {
                if let Some(progress) = progress_from_git_line(line) {
                    on_progress(progress);
                }
            });
            let options = CloneOptions {
                on_progress: Some(on_progress),
                timeout: None,
            };
            SourceControlRepositoryService::clone_repository(&service, &input, &options)
                .await
                .map_err(|failure| failure.error)
        })
    }

    fn discard_clone(
        &self,
        destination_path: String,
    ) -> BoxFuture<Result<(), SourceControlRepositoryError>> {
        let service = self.clone();
        Box::pin(async move {
            SourceControlRepositoryService::discard_clone(&service, &destination_path)
                .await
                .map_err(|failure| failure.error)
        })
    }
}
