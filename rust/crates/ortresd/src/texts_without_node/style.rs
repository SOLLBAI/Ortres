//! How a text is to be written: `resolveStylePolicy` of `GitManager.ts`.

use ortres_shared::js_text::js_trim;
use ortres_shared::server_settings::ServerProvider;
use serde_json::{Value, json};

use crate::git_execute::GitRun;
use crate::source_control::server_source_control_host::git::HostGit;
use crate::text_generation::text_generation_presets::{
    CONVENTIONAL_COMMITS_TEXT_GENERATION_POLICY, REPOSITORY_CONVENTIONS_TEXT_GENERATION_POLICY,
    TextGenerationPolicy,
};

pub const CONVENTIONAL_COMMITS: &str = "conventional_commits";
const CLAUDE: &str = "claudeAgent";
/// Larger instructions of a repository are left out.
const MAX_INSTRUCTIONS: u64 = 20_000;

/// The members that the prompts read.
fn policy_of(policy: &TextGenerationPolicy, examples: &str) -> Value {
    let with_examples = |instructions: Option<&str>| {
        let instructions = instructions.unwrap_or_default();
        if examples.is_empty() {
            instructions.to_owned()
        } else {
            format!("{instructions}\n\n{examples}")
        }
    };
    json!({
        "kind": policy.kind,
        "commitInstructions": with_examples(policy.commit_instructions),
        "changeRequestInstructions": with_examples(policy.change_request_instructions),
    })
}

/// `readRepositoryInstructions`: nothing for a file that leads out of the folder.
async fn instructions(cwd: &str, name: &'static str) -> String {
    let cwd = cwd.to_owned();
    let read = tokio::task::spawn_blocking(move || -> std::io::Result<Vec<u8>> {
        let root = std::fs::canonicalize(cwd)?;
        let path = std::fs::canonicalize(root.join(name))?;
        let file = std::fs::metadata(&path)?;
        if !path.starts_with(&root) || !file.is_file() || file.len() > MAX_INSTRUCTIONS {
            return Ok(Vec::new());
        }
        std::fs::read(path)
    });
    let read = read.await.ok().and_then(Result::ok).unwrap_or_default();
    js_trim(&String::from_utf8_lossy(&read)).to_owned()
}

async fn recent_subjects(git: &HostGit, cwd: &str) -> Vec<String> {
    let args = [
        "log",
        "-n",
        "20",
        "--no-merges",
        "--no-show-signature",
        "--pretty=format:%s",
    ];
    let args = args.map(str::to_owned).to_vec();
    let run = GitRun::new("GitManager.readRecentCommitSubjects", cwd, args);
    let Ok(listed) = git.run(run).await else {
        return Vec::new();
    };
    let subjects = listed.stdout.split('\n').map(js_trim);
    subjects
        .filter(|subject| !subject.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `style` is `sourceControlWritingStyle`, and `writer` the instance that writes.
pub async fn policy(
    git: &HostGit,
    cwd: &str,
    style: &Value,
    writer: &str,
    providers: &[ServerProvider],
) -> Value {
    match style["mode"].as_str() {
        Some(CONVENTIONAL_COMMITS) => {
            return policy_of(&CONVENTIONAL_COMMITS_TEXT_GENERATION_POLICY, "");
        }
        Some("custom") => {
            let own = style["customInstructions"].as_str().unwrap_or_default();
            let mut policy = json!({ "kind": "custom" });
            if !own.is_empty() {
                policy["commitInstructions"] = json!(own);
                policy["changeRequestInstructions"] = json!(own);
            }
            return policy;
        }
        _ => {}
    }
    let mut examples = Vec::new();
    let subjects = recent_subjects(git, cwd).await;
    if !subjects.is_empty() {
        let subjects = subjects.join("\n");
        examples.push(format!(
            "Recent commit subjects from this repository:\n{subjects}"
        ));
    }
    let agents = instructions(cwd, "AGENTS.md").await;
    if !agents.is_empty() {
        examples.push(format!("Local AGENTS.md:\n{agents}"));
    }
    let is_claude = writer == CLAUDE
        || (providers.iter())
            .any(|provider| provider["instanceId"] == writer && provider["driver"] == CLAUDE);
    if is_claude {
        let claude = instructions(cwd, "CLAUDE.md").await;
        // CLAUDE.md is often a symlink or copy of AGENTS.md.
        if !claude.is_empty() && claude != agents {
            examples.push(format!("Local CLAUDE.md:\n{claude}"));
        }
    }
    policy_of(
        &REPOSITORY_CONVENTIONS_TEXT_GENERATION_POLICY,
        &examples.join("\n\n"),
    )
}
