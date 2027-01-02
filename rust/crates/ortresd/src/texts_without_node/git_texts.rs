//! `writeCommitMessage` and `writePullRequest` of `GitManager.ts`.

use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::{BoxFuture, ready};
use ortres_provider::acp_content::utf16_prefix;
use ortres_provider::provider_core::server_text_generation_operations::CommitMessageGenerationResult;
use ortres_provider::provider_core::server_text_generation_prompts::{
    CommitMessagePromptInput, PrContentPromptInput,
};
use ortres_provider::provider_core::server_text_generation_utils::TextGenerationError;
use ortres_shared::js_text::{js_trim, js_trim_end};
use ortres_shared::project_settings::{has_project_settings_overrides, resolve_project_settings};
use ortres_shared::server_settings::{
    ModelSelection, resolve_source_control_writer_model_selection,
};
use serde_json::{Value, json};

use super::style::{CONVENTIONAL_COMMITS, policy};
use super::threads::thread_context;
use super::{Answer, Texts, Writer, text};
use crate::git_execute::GitRun;
use crate::git_run_stacked_action::{StepError, limited};
use crate::git_switch_ref::{parse_remote_names, parse_remote_ref_with_remote_names};
use crate::git_without_node::ReadHosts;
use crate::list_refs::trim_ascii;
use crate::server_source_control_provider::ReadChangeRequestTemplateInput;
use crate::source_control::server_source_control_host::git::HostGit;

/// `readChangeRequestTemplate` of the host of a folder.
pub type ReadTemplate =
    Box<dyn Fn(ReadChangeRequestTemplateInput) -> BoxFuture<'static, Option<String>> + Send + Sync>;
pub type Templates =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<ReadTemplate, StepError>> + Send + Sync>;

/// `RANGE_COMMIT_SUMMARY_MAX_OUTPUT_BYTES` and `RANGE_DIFF_SUMMARY_MAX_OUTPUT_BYTES`.
const MAX_SUMMARY_BYTES: usize = 19_000;
/// `RANGE_DIFF_PATCH_MAX_OUTPUT_BYTES`.
const MAX_PATCH_BYTES: usize = 59_000;
const MAX_SUMMARY: usize = 20_000;
const MAX_PATCH: usize = 60_000;
const MAX_SUBJECT: usize = 72;

/// The templates of the hosts of this server.
pub fn host_templates(hosts: ReadHosts) -> Templates {
    Arc::new(move |cwd| {
        let hosts = hosts();
        async move {
            let Some(hosts) = hosts else {
                let detail = "The Git hosts are not ready yet.";
                return Err(StepError::manager("runStackedAction", &cwd, detail));
            };
            let provider = hosts.providers.resolve(&cwd).await?;
            let read: ReadTemplate = Box::new(move |input| {
                let template = provider.read_change_request_template(input);
                template.unwrap_or_else(|| ready(None).boxed())
            });
            Ok(read)
        }
        .boxed()
    })
}

fn refused(error: TextGenerationError) -> StepError {
    let message = error.message();
    let mut encoded = json!({
        "_tag": "TextGenerationError",
        "operation": error.operation,
        "detail": error.detail,
    });
    if let Some(cause) = error.cause {
        encoded["cause"] = json!({ "name": "Error", "message": cause });
    }
    StepError {
        error: encoded,
        message,
    }
}

/// A failure is an answer: whoever asks ends its action with that error.
fn answered(written: Result<Value, StepError>) -> Value {
    match written {
        Ok(value) => json!({ "value": value }),
        Err(refused) => json!({ "error": refused.error, "message": refused.message }),
    }
}

/// `SourceControlTextGenerationSettings`, with what else the text needs.
struct Writing {
    writer: Writer,
    model_selection: ModelSelection,
    project_id: Option<String>,
    style: Value,
    git: HostGit,
}

impl Writing {
    async fn policy(&self, cwd: &str) -> Value {
        let writer = &self.model_selection.instance_id;
        policy(&self.git, cwd, &self.style, writer, &self.writer.providers).await
    }

    /// `resolveBaseRangeRef`: what the remote has of the base, where there is a remote.
    async fn range_base(&self, cwd: &str, base: &str) -> String {
        if base.starts_with("refs/") {
            return base.to_owned();
        }
        let commit = async {
            let primary = self.git.resolve_primary_remote_name(cwd).await.ok()?;
            let run = |operation: &'static str, args: &[&str]| {
                let args = args.iter().map(|arg| (*arg).to_owned()).collect();
                self.git.run(GitRun::new(operation, cwd, args))
            };
            let remotes = run("GitVcsDriver.listRemoteNames", &["remote"])
                .await
                .ok()?;
            let names = parse_remote_names(&remotes.stdout);
            let on_remote = match parse_remote_ref_with_remote_names(base, &names) {
                Some(_) => trim_ascii(base).to_owned(),
                None => format!("{primary}/{base}"),
            };
            let commit = format!("refs/remotes/{on_remote}^{{commit}}");
            let args = ["rev-parse", "--verify", commit.as_str()];
            let parsed = run("GitVcsDriver.resolveRemoteTrackingCommit", &args).await;
            Some(js_trim(&parsed.ok()?.stdout).to_owned())
        };
        if let Some(commit) = commit.await {
            return commit;
        }
        // A tag with the same name wins over a short branch name in Git, so pin a local branch.
        let local = format!("refs/heads/{base}");
        let commit = format!("{local}^{{commit}}");
        let args = ["rev-parse", "--verify", commit.as_str()];
        let parsed = self
            .git
            .run(GitRun::new(
                "GitVcsDriver.resolveLocalBaseCommit",
                cwd,
                args.iter().map(|arg| (*arg).to_owned()).collect(),
            ))
            .await;
        if parsed.is_ok_and(|parsed| !js_trim(&parsed.stdout).is_empty()) {
            local
        } else {
            base.to_owned()
        }
    }

    async fn range(
        &self,
        operation: &str,
        cwd: &str,
        args: &[&str],
        max_output: usize,
    ) -> Result<String, StepError> {
        let args = args.iter().map(|arg| (*arg).to_owned()).collect();
        let mut run = GitRun::new(operation, cwd, args);
        run.max_output = max_output;
        run.append_truncation_marker = true;
        Ok(self.git.run(run).await?.stdout)
    }

    /// `readRangeContext`: the commits, their diff stat and their patch.
    async fn range_context(&self, cwd: &str, base: &str) -> Result<[String; 3], StepError> {
        let commits = format!("{base}..HEAD");
        let changes = format!("{base}...HEAD");
        let log = [
            "log",
            "--oneline",
            "--no-color",
            "--no-decorate",
            "--no-show-signature",
            "--end-of-options",
            &commits,
        ];
        let stat = [
            "-c",
            "diff.relative=false",
            "diff",
            "--stat",
            "--no-color",
            "--end-of-options",
            &changes,
        ];
        let patch = [
            "-c",
            "diff.relative=false",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--patch",
            "--minimal",
            "--end-of-options",
            &changes,
        ];
        let (log, stat, patch) = tokio::join!(
            self.range(
                "GitVcsDriver.readRangeContext.log",
                cwd,
                &log,
                MAX_SUMMARY_BYTES
            ),
            self.range(
                "GitVcsDriver.readRangeContext.diffStat",
                cwd,
                &stat,
                MAX_SUMMARY_BYTES
            ),
            self.range(
                "GitVcsDriver.readRangeContext.diffPatch",
                cwd,
                &patch,
                MAX_PATCH_BYTES
            ),
        );
        Ok([log?, stat?, patch?])
    }
}

/// A backstop for models that ignore the preset's lowercase instruction: the first word after the
/// type gets a small letter, unless it is an acronym or a name like GitHub.
fn with_small_description(subject: &str) -> String {
    let unchanged = || subject.to_owned();
    let is_small = |character: char| character.is_ascii_lowercase();
    let rest = subject.trim_start_matches(is_small);
    if rest.len() == subject.len() {
        return unchanged();
    }
    let rest = match rest.strip_prefix('(') {
        Some(scope) => match scope.split_once(')') {
            Some((_, rest)) => rest,
            None => return unchanged(),
        },
        None => rest,
    };
    let rest = rest.strip_prefix('!').unwrap_or(rest);
    let Some(description) = rest.strip_prefix(": ") else {
        return unchanged();
    };
    let Some(word) = description.strip_prefix(|first: char| first.is_ascii_uppercase()) else {
        return unchanged();
    };
    let after = word.trim_start_matches(is_small);
    if after.starts_with(|next: char| next.is_ascii_alphanumeric()) {
        return unchanged();
    }
    let (kind, word) = subject.split_at(subject.len() - description.len());
    let (word, after) = word.split_at(description.len() - after.len());
    format!("{kind}{}{after}", word.to_ascii_lowercase())
}

/// `sanitizeCommitMessage`.
fn sanitized(generated: CommitMessageGenerationResult, conventional: bool) -> Value {
    let subject = js_trim(&generated.subject);
    let subject = js_trim(subject.split('\n').next().unwrap_or_default());
    let subject = js_trim(subject.trim_end_matches('.'));
    let subject = if conventional {
        with_small_description(subject)
    } else {
        subject.to_owned()
    };
    let subject = match js_trim_end(utf16_prefix(&subject, MAX_SUBJECT)) {
        "" => "Update project files",
        subject => subject,
    };
    let mut message = json!({ "subject": subject, "body": js_trim(&generated.body) });
    if let Some(branch) = generated.branch {
        message["branch"] = json!(branch);
    }
    message
}

impl Texts {
    /// `projectSettingsFor`.
    async fn project_of(&self, input: &Value) -> Option<String> {
        let threads = &self.0.threads;
        if let Some(thread_id) = input["threadId"].as_str()
            && let Some(project_id) = threads.project_of(thread_id).await
        {
            return Some(project_id);
        }
        if let Some(project_id) = input["projectId"].as_str() {
            return Some(project_id.to_owned());
        }
        threads.project_at(input["cwd"].as_str()?).await
    }

    /// `textGenerationSettingsFor`.
    async fn writing(&self, cwd: &str, input: &Value) -> Result<Writing, StepError> {
        let failed = |detail: &str| StepError::manager("runStackedAction", cwd, detail);
        let settings = self.settings().await;
        let settings = settings.ok_or_else(|| failed("Failed to get server settings."))?;
        let writer = self.writer().await.map_err(|detail| failed(&detail))?;
        let git = (self.0.git)().ok_or_else(|| failed("Git is not available."))?;
        let overrides = settings.get("projectSettingsOverrides");
        let overrides = overrides.and_then(Value::as_object);
        let (settings, project_id) = if overrides.is_some_and(has_project_settings_overrides) {
            let project_id = self.project_of(input).await;
            let resolved = resolve_project_settings(&settings, project_id.as_deref(), None, None);
            (resolved.settings, project_id)
        } else {
            (settings, None)
        };
        Ok(Writing {
            model_selection: resolve_source_control_writer_model_selection(
                &settings,
                Some(&writer.providers),
                project_id.as_deref(),
            ),
            writer,
            project_id,
            style: (settings.get("sourceControlWritingStyle").cloned()).unwrap_or_default(),
            git: HostGit::new(git, Arc::clone(&self.0.definitions)),
        })
    }

    pub(super) async fn commit(&self, input: &Value) -> Answer {
        let cwd = text(input, "cwd")?;
        let mut prompt = CommitMessagePromptInput {
            branch: input["branch"].as_str().map(str::to_owned),
            staged_summary: text(input, "stagedSummary")?.to_owned(),
            staged_patch: text(input, "stagedPatch")?.to_owned(),
            include_branch: (input["includeBranch"] == true).then_some(true),
            policy: None,
        };
        let written = async {
            let writing = self.writing(cwd, input).await?;
            prompt.policy = Some(writing.policy(cwd).await);
            let (texts, project_id) = (&writing.writer.texts, writing.project_id.as_deref());
            let selection = &writing.model_selection;
            let generated = texts.generate_commit_message(cwd, selection, project_id, prompt);
            let conventional = writing.style["mode"] == CONVENTIONAL_COMMITS;
            Ok(sanitized(generated.await.map_err(refused)?, conventional))
        };
        Ok(answered(written.await))
    }

    pub(super) async fn pull_request(&self, input: &Value) -> Answer {
        let cwd = text(input, "cwd")?;
        let (base_branch, base) = (text(input, "baseBranch")?, text(input, "baseRef")?);
        let head_branch = text(input, "headBranch")?;
        let written = async {
            let writing = self.writing(cwd, input).await?;
            let read_template = (self.0.templates)(cwd.to_owned()).await?;
            let base = writing.range_base(cwd, base).await;
            let [commits, summary, patch] = writing.range_context(cwd, &base).await?;
            let policy = writing.policy(cwd).await;
            let template = if writing.style["followChangeRequestTemplates"] == false {
                None
            } else {
                let input = ReadChangeRequestTemplateInput {
                    cwd: cwd.to_owned(),
                    treeish: base,
                };
                read_template(input).await
            };
            let thread = thread_context(
                self.0.threads.as_ref(),
                input["threadId"].as_str(),
                &writing.writer.providers,
            );
            let thread = thread.await;
            let prompt = PrContentPromptInput {
                base_branch: base_branch.to_owned(),
                head_branch: head_branch.to_owned(),
                commit_summary: limited(&commits, MAX_SUMMARY),
                diff_summary: limited(&summary, MAX_SUMMARY),
                diff_patch: limited(&patch, MAX_PATCH),
                change_request_template: template,
                thread_context: thread.history,
                produced_by: thread.produced_by,
                policy: Some(policy),
            };
            let (texts, project_id) = (&writing.writer.texts, writing.project_id.as_deref());
            let selection = &writing.model_selection;
            let generated = texts.generate_pr_content(cwd, selection, project_id, prompt);
            let generated = generated.await.map_err(refused)?;
            Ok(json!({ "title": generated.title, "body": generated.body }))
        };
        Ok(answered(written.await))
    }
}
