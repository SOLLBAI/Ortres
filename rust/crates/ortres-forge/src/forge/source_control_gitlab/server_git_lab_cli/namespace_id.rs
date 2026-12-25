//! Port of `packages/source-control-gitlab/src/server/GitLabCli.ts` lines 770-920.
#![allow(dead_code)]

use ortres_shared::js_text::js_trim;

use super::git_lab_cli::{
    ExecuteInput, GitLabCli, GitLabMergeRequestProject, RawGitLabDefaultBranchSchema,
    RawGitLabNamespaceSchema, decode, draft_title, encode_uri_component,
    normalize_repository_clone_urls, parse_repository_path, repository_decode_error,
    source_ref_name,
};
use super::{
    DecodeContext, ExecutionContext, GitLabCliError, GitLabMergeRequestBodyReadError,
    GitLabNamespaceDecodeError, GitLabRepositoryCloneUrls,
};
use crate::server_source_control_provider::SourceControlRefSelector;

/// The input of `createMergeRequest`.
#[derive(Debug, Clone, Default)]
pub struct CreateMergeRequestInput {
    pub cwd: String,
    pub base_branch: String,
    pub head_selector: String,
    pub source: Option<SourceControlRefSelector>,
    pub target: Option<SourceControlRefSelector>,
    pub title: String,
    pub body_file: String,
    pub draft: Option<bool>,
}

/// `fileSystem.readFileString`, which drops a byte order mark.
async fn read_file_string(path: String) -> Result<String, String> {
    let bytes = tokio::task::spawn_blocking(move || std::fs::read(path))
        .await
        .map_err(|cause| cause.to_string())?
        .map_err(|cause| cause.to_string())?;
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

impl GitLabCli {
    pub async fn create_repository(
        &self,
        cwd: &str,
        repository: &str,
        visibility: &str,
    ) -> Result<GitLabRepositoryCloneUrls, GitLabCliError> {
        let (namespace_path, project_path) = parse_repository_path(repository);
        let namespace_id = match namespace_path {
            None => None,
            Some(namespace_path) => {
                let endpoint = format!("namespaces/{}", encode_uri_component(&namespace_path));
                let input = ExecuteInput::new(cwd, &["api", &endpoint]);
                let result = self.execute(input).await?;
                let namespace: RawGitLabNamespaceSchema =
                    decode(js_trim(&result.stdout)).map_err(|cause| {
                        GitLabCliError::NamespaceDecode(GitLabNamespaceDecodeError {
                            context: DecodeContext {
                                command: "glab",
                                cwd: cwd.to_string(),
                                cause: Some(cause),
                            },
                            namespace_path,
                        })
                    })?;
                Some(namespace.id)
            }
        };
        let path = format!("path={project_path}");
        let name = format!("name={project_path}");
        let visibility = format!("visibility={visibility}");
        let namespace_id = namespace_id.map(|id| format!("namespace_id={id}"));
        let mut args = vec![
            "api",
            "--method",
            "POST",
            "projects",
            "--raw-field",
            &path,
            "--raw-field",
            &name,
            "--raw-field",
            &visibility,
        ];
        if let Some(namespace_id) = &namespace_id {
            args.extend(["--raw-field", namespace_id]);
        }
        let result = self.execute(ExecuteInput::new(cwd, &args)).await?;
        decode(js_trim(&result.stdout))
            .map(normalize_repository_clone_urls)
            .map_err(|cause| {
                repository_decode_error("createRepository", cwd, Some(repository), cause)
            })
    }

    pub async fn create_merge_request(
        &self,
        input: CreateMergeRequestInput,
    ) -> Result<(), GitLabCliError> {
        // A confined glab (Snap) has a private /tmp, so it cannot open the server's body file.
        let description = read_file_string(input.body_file.clone())
            .await
            .map_err(|cause| {
                GitLabCliError::BodyRead(GitLabMergeRequestBodyReadError {
                    context: ExecutionContext {
                        operation: "createMergeRequest",
                        command: "glab",
                        cwd: input.cwd.clone(),
                        cause: Some(cause),
                    },
                })
            })?;
        let mut project = ":fullpath".to_string();
        let mut target_project_id = None;
        let named = |value: Option<&String>| value.filter(|value| !value.is_empty()).cloned();
        if let Some(source) = &input.source {
            let repository = named(source.repository.as_ref());
            let owner = named(source.owner.as_ref());
            if repository.is_some() || owner.is_some() {
                let lookup = ExecuteInput::new(&input.cwd, &["api", "projects/:fullpath"]);
                let result = self.execute(lookup).await?;
                let target: GitLabMergeRequestProject =
                    decode(&result.stdout).map_err(|cause| {
                        repository_decode_error("createMergeRequest", &input.cwd, None, cause)
                    })?;
                let path = source.repository.clone().unwrap_or_else(|| {
                    format!(
                        "{}/{}",
                        source.owner.as_deref().unwrap_or_default(),
                        target.path
                    )
                });
                project = encode_uri_component(&path);
                target_project_id = Some(target.id);
            }
        }
        let endpoint = format!("projects/{project}/merge_requests");
        let source_branch = format!(
            "source_branch={}",
            source_ref_name(&input.head_selector, input.source.as_ref())
        );
        let target_branch = format!(
            "target_branch={}",
            input
                .target
                .as_ref()
                .map_or(&input.base_branch, |target| &target.ref_name)
        );
        let target_project = target_project_id.map(|id| format!("target_project_id={id}"));
        let title = if input.draft == Some(true) {
            format!("title={}", draft_title(&input.title))
        } else {
            format!("title={}", input.title)
        };
        let mut args = vec![
            "api",
            "--method",
            "POST",
            &endpoint,
            "--raw-field",
            &source_branch,
            "--raw-field",
            &target_branch,
        ];
        if let Some(target_project) = &target_project {
            args.extend(["--raw-field", target_project]);
        }
        args.extend(["--raw-field", &title, "--field", "description=@-"]);
        let request = ExecuteInput {
            stdin: Some(description),
            ..ExecuteInput::new(&input.cwd, &args)
        };
        self.execute(request).await.map(|_| ())
    }

    pub async fn get_default_branch(&self, cwd: &str) -> Result<Option<String>, GitLabCliError> {
        let input = ExecuteInput::new(cwd, &["api", "projects/:fullpath"]);
        let result = self.execute(input).await?;
        decode::<RawGitLabDefaultBranchSchema>(js_trim(&result.stdout))
            .map(|value| value.default_branch)
            .map_err(|cause| repository_decode_error("getDefaultBranch", cwd, None, cause))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::forge::source_control_gitlab::server_git_lab_cli::git_lab_cli::tests::{
        cli, output,
    };

    fn request(body_file: &std::path::Path, title: &str) -> CreateMergeRequestInput {
        CreateMergeRequestInput {
            cwd: "/repo".into(),
            base_branch: "main".into(),
            head_selector: "feature/fix".into(),
            title: title.into(),
            body_file: body_file.to_string_lossy().into_owned(),
            ..CreateMergeRequestInput::default()
        }
    }

    #[tokio::test]
    async fn sends_the_description_on_stdin() {
        let directory = tempfile::tempdir().unwrap();
        let body = directory.path().join("ortres-pr-body.md");
        std::fs::write(&body, "## Summary\n\nFixes the thing.\n").unwrap();
        let (api, calls) = cli(&[], |_| Ok(output("{}")));
        api.create_merge_request(request(&body, "Add MR"))
            .await
            .unwrap();
        let calls = calls.lock().unwrap();
        let path = body.to_string_lossy();
        assert!(!calls[0].args.join(" ").contains(&*path));
        assert!(calls[0].args.iter().any(|arg| arg == "description=@-"));
        assert_eq!(
            calls[0].stdin.as_deref(),
            Some("## Summary\n\nFixes the thing.\n")
        );
    }

    #[tokio::test]
    async fn skips_glab_when_the_description_cannot_be_read() {
        let directory = tempfile::tempdir().unwrap();
        let (api, calls) = cli(&[], |_| Ok(output("{}")));
        let missing = directory.path().join("missing.md");
        let error = api
            .create_merge_request(request(&missing, "Add MR"))
            .await
            .unwrap_err();
        assert_eq!(error.tag(), "GitLabMergeRequestBodyReadError");
        assert_eq!(
            error.detail(),
            "The merge request description could not be read."
        );
        assert!(calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn creates_same_project_requests_and_drafts_by_title_prefix() {
        let body = tempfile::NamedTempFile::new().unwrap();
        let (api, calls) = cli(&[], |_| Ok(output("{}")));
        api.create_merge_request(request(body.path(), "Fix remote flow"))
            .await
            .unwrap();
        assert_eq!(
            calls.lock().unwrap()[0].args,
            [
                "api",
                "--method",
                "POST",
                "projects/:fullpath/merge_requests",
                "--raw-field",
                "source_branch=feature/fix",
                "--raw-field",
                "target_branch=main",
                "--raw-field",
                "title=Fix remote flow",
                "--field",
                "description=@-",
            ]
        );
        for (title, expected) in [
            ("Fix remote flow", "title=Draft: Fix remote flow"),
            ("draft: Fix remote flow", "title=draft: Fix remote flow"),
            ("[Draft] Fix remote flow", "title=[Draft] Fix remote flow"),
        ] {
            calls.lock().unwrap().clear();
            api.create_merge_request(CreateMergeRequestInput {
                draft: Some(true),
                ..request(body.path(), title)
            })
            .await
            .unwrap();
            let calls = calls.lock().unwrap();
            let sent = calls[0].args.iter().find(|arg| arg.starts_with("title="));
            assert_eq!(sent.map(String::as_str), Some(expected));
        }
    }
}
